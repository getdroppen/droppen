//! First-class Antigravity (`agy`) provider for the Droppen server.
//!
//! Runs `agy acp` over the shared [`droppen_acp`] JSON-RPC protocol engine while
//! integrating directly with [`droppen_accounts`] for machine-wide multi-account
//! storage, interactive PTY login (`agy acp --login`), quota probing
//! (`agy usage --json`), rate-limit resting, and automatic account rotation.

#![deny(missing_docs, unreachable_pub)]

pub mod auth_login;
mod driver;
pub mod limits;
pub mod login;
pub mod models;
pub mod quota;
pub mod sessions;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use droppen_accounts::store::AccountProvider;
use droppen_acp::acp_base_env;
use droppen_acp::client::FsGuard;
use droppen_acp::launch::{launch_acp, LaunchSpec, StartedAcp};
use droppen_acp::option_cache::{Offered, OptionCache};
use droppen_acp::protocol::{ConfigOption, SessionModes};
use droppen_acp::runtime::Transcript;
use droppen_acp::store::{archive_file, unarchive_file};
use droppen_acp::transcript::{read_latest_header, Record};
use droppen_instance::paths::Paths;
use droppen_base::process_env::{clean_env_bare, Env};
use droppen_provider::children::ProcessTableCache;
use droppen_provider::common::{new_uuid, session_workdir, QueueOutcome, ResidentState};
use droppen_provider::idle_exit::IdlePolicyOverride;
use droppen_provider::models::{StartedOn, TURBO_PERMISSION};
use droppen_provider::{
    require_provider, AccountChoice, ArchiveCleanup, Capabilities, DriverStatesBuilder, InjectError,
    InjectionRegistry, PermissionOutcome, PermissionReply, Provider, ProviderRuns, Run, RunHost, SendOptions, SendTo,
    Sent, SpawnGate, StartAt,
};
use droppen_sessions::{Injection, Source};
use futures_util::future::BoxFuture;
use tokio::sync::mpsc;

use crate::driver::{Driver, Handle, Message, State};
use crate::models::AgyModels;

const START_TIMEOUT: Duration = Duration::from_secs(120);

/// Launch configuration for one `agy acp` child process.
pub(crate) struct AgyLaunchSpec {
    pub(crate) args: Vec<String>,
    pub(crate) env: Vec<(String, String)>,
}

impl AgyLaunchSpec {
    /// Resolve command-line arguments and environment for `account_id`
    /// (`None` = local login under `~/.gemini`) and Turbo mode.
    pub(crate) async fn resolve(host: &RunHost, account_id: Option<&str>, turbo: bool) -> Result<Self, InjectError> {
        let mut args = vec!["acp".to_string()];
        let mut env = Vec::new();
        if let Some(id) = account_id {
            let launch = host.accounts.account_env(id).await?;
            require_provider(&launch, AccountProvider::Agy)?;
            args.extend(launch.extra_args);
            env.extend(launch.env);
        }
        if turbo {
            args.push("--dangerously-skip-permissions".to_string());
        }
        Ok(Self { args, env })
    }
}

/// Spawn `agy` with `spec` in `workdir`.
pub(crate) async fn launch_agy(spec: &AgyLaunchSpec, workdir: &Path, paths: &Paths) -> Result<StartedAcp, InjectError> {
    let mut base_env: Env = clean_env_bare();
    let mut fallback: Env = acp_base_env(&paths.home);
    for (k, v) in &spec.env {
        base_env.insert(k.clone(), v.clone());
        fallback.insert(k.clone(), v.clone());
    }
    launch_acp(LaunchSpec {
        label: "`agy`",
        program: "agy",
        args: &spec.args,
        workdir,
        base_env,
        fallback_env: Some(fallback),
        not_found_error: Some("the `agy` CLI is not on PATH; install Antigravity CLI 1.5.26+ first"),
        install_hint: None,
        guard: FsGuard::of(paths, workdir),
    })
    .await
}

/// Live Antigravity sessions and per-login option cache.
pub struct AgyRuns {
    /// Shared provider host (accounts, quota, alerts, paths).
    pub host: Arc<RunHost>,
    handles: Mutex<HashMap<String, Handle>>,
    options_cache: OptionCache,
    idle_exit_override: IdlePolicyOverride,
    pub(crate) process_cache: ProcessTableCache,
}

impl AgyRuns {
    /// Construct a new Antigravity run registry on `host`.
    pub fn new(host: Arc<RunHost>) -> Arc<Self> {
        Arc::new(Self {
            host,
            handles: Mutex::new(HashMap::new()),
            options_cache: OptionCache::new(),
            idle_exit_override: IdlePolicyOverride::from_env(),
            process_cache: ProcessTableCache::default(),
        })
    }

    pub(crate) fn effective_idle_grace(&self, id: &str) -> Option<Duration> {
        self.idle_exit_override.effective_grace(&self.host.paths, Source::Agy, id)
    }

    pub(crate) fn idle_env_override(&self) -> Option<Option<Duration>> {
        self.idle_exit_override.get()
    }

    fn cache_key(account_id: Option<&str>) -> &str {
        account_id.unwrap_or("local")
    }

    /// Probe (or return cached) model, effort, and mode options for `account_id`.
    pub(crate) async fn options_for(self: &Arc<Self>, account_id: Option<&str>) -> Result<Offered, InjectError> {
        let key = Self::cache_key(account_id);
        self.options_cache
            .get_or_probe(key, || async {
                let scratch = tempfile::Builder::new()
                    .prefix("droppen-agy-probe-")
                    .tempdir()
                    .map_err(|e| InjectError::Internal(e.to_string()))?;
                let spec = AgyLaunchSpec::resolve(&self.host, account_id, false).await?;
                let started = launch_agy(&spec, scratch.path(), &self.host.paths).await?;
                started
                    .probe_options(
                        scratch.path(),
                        START_TIMEOUT,
                        Duration::from_secs(5),
                        "Antigravity",
                        |s| self.host.redact(s),
                    )
                    .await
            })
            .await
    }

    /// Report the model and effort a session started on.
    pub(crate) async fn started_on(&self, id: &str, model: Option<&str>, effort: Option<&str>) -> StartedOn {
        if let Some(handle) = self.handle(id) {
            let (live_model, live_effort) = handle.model_and_effort();
            return StartedOn::picked(live_model.as_deref().or(model), live_effort.as_deref().or(effort));
        }
        StartedOn::picked(model, effort)
    }

    fn handle(&self, id: &str) -> Option<Handle> {
        let mut guard = self.handles.lock().unwrap_or_else(|e| e.into_inner());
        let handle = guard.get(id)?.clone();
        if !handle.is_alive() {
            guard.remove(id);
            return None;
        }
        Some(handle)
    }

    #[cfg(test)]
    pub(crate) fn handle_for_test(&self, id: &str) -> Option<Handle> {
        self.handle(id)
    }

    /// Start a brand-new Antigravity session, resolving its account via the
    /// rotation pool when no explicit account was named.
    pub async fn start_session(
        self: &Arc<Self>,
        gate: &SpawnGate,
        cwd: &str,
        text: &str,
        options: &SendOptions,
    ) -> Result<String, InjectError> {
        let _permit = gate.permit().await;
        let workdir = session_workdir(&self.host.paths, Some(cwd));
        let account_id = self.host.resolve_account(AccountProvider::Agy, options, None).await;
        let turbo = options.permission.as_deref() == Some(TURBO_PERMISSION);

        let spec = AgyLaunchSpec::resolve(&self.host, account_id.as_deref(), turbo).await?;
        let mut started = launch_agy(&spec, &workdir, &self.host.paths).await?;
        let (perms_tx, perms_rx) = mpsc::unbounded_channel();
        started.client.attach_permissions(perms_tx);

        let opened = match tokio::time::timeout(START_TIMEOUT, started.conn.open(None, &workdir, Vec::new(), Vec::new(), START_TIMEOUT)).await {
            Ok(Ok(opened)) => opened,
            Ok(Err(error)) => return Err(started.fail("Antigravity", error.to_string(), |s| self.host.redact(s)).await),
            Err(_) => {
                return Err(started
                    .fail("Antigravity", "timed out starting Antigravity session".into(), |s| self.host.redact(s))
                    .await);
            }
        };

        let session_id = new_uuid();
        let transcripts = crate::sessions::store(&self.host.paths);
        tokio::fs::create_dir_all(transcripts.dir())
            .await
            .map_err(|e| InjectError::Internal(format!("cannot create agy-sessions directory: {e}")))?;
        let transcript_path = transcripts
            .flat_file(&session_id)
            .ok_or_else(|| InjectError::Internal("generated invalid session id".into()))?;

        // Write initial session header record.
        let mut transcript = Transcript::open(&transcript_path)
            .await
            .map_err(|e| InjectError::Internal(format!("cannot open session transcript: {e}")))?;
        let header = Record::Session {
            id: &session_id,
            agent: "agy",
            agent_session_id: &opened.id,
            cwd: &workdir.to_string_lossy(),
        }
        .stamped();
        transcript.append(&[header]).await;

        if let Some(acc) = account_id.as_deref() {
            self.host
                .accounts
                .bind_session_account(&session_id, Some(acc), AccountProvider::Agy)
                .await?;
        }

        let handle = self.spawn_driver(
            session_id.clone(),
            opened.id,
            workdir,
            transcript,
            started,
            perms_rx,
            opened.options,
            opened.modes,
            opened.available_models,
            account_id.clone(),
            turbo,
        );

        let msg = build_message(text, options, account_id);
        handle.send(msg, options.placement()).await?;
        Ok(session_id)
    }

    /// Send a message to an existing Antigravity session, reopening it via
    /// `session/load` if its process is not currently resident.
    pub async fn send_to_session(
        self: &Arc<Self>,
        gate: &SpawnGate,
        id: &str,
        text: &str,
        options: &SendOptions,
    ) -> Result<Sent, InjectError> {
        let explicit_account = match &options.account {
            AccountChoice::Account(acc) => {
                let launch = self.host.accounts.account_env(acc).await?;
                require_provider(&launch, AccountProvider::Agy)?;
                self.host
                    .accounts
                    .bind_session_account(id, Some(acc), AccountProvider::Agy)
                    .await?;
                Some(acc.clone())
            }
            AccountChoice::Local => {
                self.host
                    .accounts
                    .bind_session_account(id, None, AccountProvider::Agy)
                    .await?;
                None
            }
            _ => None,
        };

        if let Some(handle) = self.handle(id) {
            let msg = build_message(text, options, explicit_account);
            return handle.send(msg, options.placement()).await;
        }

        let _permit = gate.permit().await;
        if let Some(handle) = self.handle(id) {
            let msg = build_message(text, options, explicit_account);
            return handle.send(msg, options.placement()).await;
        }

        let transcript_path = crate::sessions::store(&self.host.paths)
            .locate_flat(id)
            .await
            .ok_or_else(|| InjectError::message("Antigravity session not found"))?;
        let header = read_latest_header(&transcript_path)
            .await
            .ok_or_else(|| InjectError::message("unreadable Antigravity session header"))?;
        let workdir = session_workdir(&self.host.paths, header.cwd.as_deref());
        let account_id = self
            .host
            .accounts
            .session_account_id_for(id, AccountProvider::Agy)
            .await;
        let turbo = options
            .permission
            .as_deref()
            .or(options.picks.permission.as_deref())
            == Some(TURBO_PERMISSION);

        let spec = AgyLaunchSpec::resolve(&self.host, account_id.as_deref(), turbo).await?;
        let mut started = launch_agy(&spec, &workdir, &self.host.paths).await?;
        let (perms_tx, perms_rx) = mpsc::unbounded_channel();
        started.client.attach_permissions(perms_tx);

        let mut transcript = Transcript::open(&transcript_path)
            .await
            .map_err(|e| InjectError::Internal(format!("cannot open session transcript: {e}")))?;
        // Try reopening the native session; if the account changed while idle
        // and no longer holds that native session id, fall back to a fresh
        // native session with transcript handoff context.
        let opened = match tokio::time::timeout(
            START_TIMEOUT,
            started.conn.open(header.agent_session_id.as_deref(), &workdir, Vec::new(), Vec::new(), START_TIMEOUT),
        )
        .await
        {
            Ok(Ok(opened)) => opened,
            _ => {
                let opened = match tokio::time::timeout(START_TIMEOUT, started.conn.open(None, &workdir, Vec::new(), Vec::new(), START_TIMEOUT)).await {
                    Ok(Ok(opened)) => opened,
                    Ok(Err(error)) => {
                        return Err(started.fail("Antigravity", error.to_string(), |s| self.host.redact(s)).await);
                    }
                    Err(_) => {
                        return Err(started
                            .fail("Antigravity", "timed out reopening Antigravity session".into(), |s| self.host.redact(s))
                            .await);
                    }
                };
                let switch = Record::SessionSwitch {
                    agent_session_id: &opened.id,
                    account_id: account_id.as_deref(),
                }
                .stamped();
                transcript.append(&[switch]).await;
                opened
            }
        };

        transcript.append_replay_if_empty(&opened.replay).await;

        let handle = self.spawn_driver(
            id.to_owned(),
            opened.id,
            workdir,
            transcript,
            started,
            perms_rx,
            opened.options,
            opened.modes,
            opened.available_models,
            account_id.clone(),
            turbo,
        );
        let msg = build_message(text, options, account_id);
        handle.send(msg, options.placement()).await
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_driver(
        self: &Arc<Self>,
        session_id: String,
        agent_session_id: String,
        workdir: PathBuf,
        transcript: Transcript,
        started: StartedAcp,
        perms_rx: mpsc::UnboundedReceiver<droppen_acp::client::IncomingPermission>,
        options: Vec<ConfigOption>,
        modes: Option<SessionModes>,
        available_models: Vec<String>,
        account_id: Option<String>,
        turbo: bool,
    ) -> Handle {
        let (tx, cmds) = mpsc::unbounded_channel();
        let state = Arc::new(Mutex::new(State::opened(options, modes, available_models, turbo, account_id.clone())));
        let handle = Handle::new(tx, state.clone());
        self.handles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(session_id.clone(), handle.clone());

        let runs_weak = Arc::downgrade(self);
        let remove_id = session_id.clone();
        let on_exit = Box::new(move || {
            if let Some(runs) = runs_weak.upgrade() {
                runs.handles.lock().unwrap_or_else(|e| e.into_inner()).remove(&remove_id);
            }
        });

        let driver = Driver::new(
            session_id,
            agent_session_id,
            workdir,
            transcript,
            self.host.clone(),
            Arc::downgrade(self),
            state,
            cmds,
            perms_rx,
            started.process,
            started.stderr,
            started.client,
            started.conn,
            account_id,
            turbo,
            on_exit,
        );
        tokio::spawn(driver.run());
        handle
    }
}

fn build_message(text: &str, options: &SendOptions, account: Option<String>) -> Message {
    let picked = |v: &Option<String>| v.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    Message {
        id: options.message_id.clone().unwrap_or_else(new_uuid),
        text: text.to_string(),
        images: options.images.clone(),
        files: options.files.clone(),
        model: picked(&options.model).or_else(|| picked(&options.picks.model)),
        effort: picked(&options.effort).or_else(|| picked(&options.picks.effort)),
        permission: picked(&options.permission).or_else(|| picked(&options.picks.permission)),
        account,
        switches: 0,
        is_continuation: false,
    }
}

impl ProviderRuns for AgyRuns {
    fn source(&self) -> Source {
        Source::Agy
    }

    fn host(&self) -> &Arc<RunHost> {
        &self.host
    }

    fn add_to(&self, states: &mut DriverStatesBuilder) {
        let handles: Vec<(String, Handle)> = self
            .handles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(_, h)| h.is_alive())
            .map(|(id, h)| (id.clone(), h.clone()))
            .collect();
        for (id, handle) in handles {
            let key = self.host.key_of(Source::Agy, &id);
            states.resident(key.clone(), handle.state().into());
            if let Some(inj) = handle.injection() {
                states.run(key, inj);
            }
        }
    }

    fn cli_name(&self) -> &'static str {
        "agy"
    }

    fn permission_holders(&self) -> Vec<String> {
        self.handles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(_, h)| h.is_alive())
            .map(|(id, _)| id.clone())
            .collect()
    }
}

/// First-class Antigravity (`agy`) provider implementing [`Provider`] and [`Run`].
pub struct Agy {
    runs: Arc<AgyRuns>,
    models: AgyModels,
}

impl Agy {
    /// Create the Antigravity provider over `registry`'s shared host.
    pub fn new(registry: Arc<InjectionRegistry>) -> Self {
        let runs = AgyRuns::new(registry.host.clone());
        let models = AgyModels::new(runs.clone());
        Self { runs, models }
    }

    /// Underlying live run registry.
    pub fn agy_runs(&self) -> Arc<AgyRuns> {
        self.runs.clone()
    }
}

impl Provider for Agy {
    fn source(&self) -> Source {
        Source::Agy
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            questions: false,
            permissions: true,
            chats: false,
            chat_attachments: false,
            chat_inline_attachments: false,
            schedules: true,
            rotations: true,
            transcript_permission_backfill: true,
        }
    }

    fn run(&self) -> &dyn Run {
        self
    }

    fn runs(&self) -> Arc<dyn ProviderRuns> {
        self.runs.clone()
    }

    fn models(&self) -> &dyn droppen_provider::models::Models {
        &self.models
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn purge_archived<'a>(&'a self, paths: &'a droppen_instance::paths::Paths, cutoff_ms: i64) -> BoxFuture<'a, droppen_sessions::Purged> {
        Box::pin(async move {
            let skip = |id: &str| droppen_provider::has_work_in_flight(self.resident(id).as_ref());
            crate::sessions::purge_archived(paths, cutoff_ms, &skip).await
        })
    }
}

impl Run for Agy {
    fn send<'a>(&'a self, gate: &'a SpawnGate, to: SendTo<'a>) -> BoxFuture<'a, Result<Sent, InjectError>> {
        Box::pin(self.runs.send_to_session(gate, to.id, to.text, to.options))
    }

    fn start<'a>(&'a self, gate: &'a SpawnGate, at: StartAt<'a>) -> BoxFuture<'a, Result<String, InjectError>> {
        Box::pin(self.runs.start_session(gate, at.cwd, at.text, at.options))
    }

    fn injection(&self, id: &str) -> Option<Injection> {
        self.runs.handle(id).and_then(|h| h.injection())
    }

    fn resident(&self, id: &str) -> Option<ResidentState> {
        self.runs.handle(id).map(|h| h.state())
    }

    fn schedule_busy(&self, id: &str) -> Option<&'static str> {
        self.resident(id)
            .filter(|state| droppen_provider::has_work_in_flight(Some(state)))
            .map(|_| "previous Antigravity run is still in progress")
    }

    fn recheck_holds(&self) {
        let handles: Vec<Handle> = self
            .runs
            .handles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        for handle in handles {
            handle.recheck_hold();
        }
    }

    fn drop_queued<'a>(&'a self, id: &'a str, qid: &'a str) -> BoxFuture<'a, QueueOutcome> {
        Box::pin(async move {
            match self.runs.handle(id) {
                Some(handle) => handle.drop_queued(qid).await,
                None => QueueOutcome::NoResident,
            }
        })
    }

    fn steer_queued<'a>(&'a self, id: &'a str, qid: &'a str) -> BoxFuture<'a, QueueOutcome> {
        Box::pin(async move {
            match self.runs.handle(id) {
                Some(handle) => handle.steer_queued(qid).await,
                None => QueueOutcome::NoResident,
            }
        })
    }

    fn interrupt(&self, id: &str) -> bool {
        self.runs.handle(id).is_some_and(|h| h.interrupt())
    }

    fn respond_permission<'a>(
        &'a self,
        id: &'a str,
        request_id: &'a str,
        reply: PermissionReply,
        by: Option<String>,
    ) -> BoxFuture<'a, PermissionOutcome> {
        Box::pin(async move {
            match self.runs.handle(id) {
                Some(handle) => handle.respond_permission(request_id, reply, by).await,
                None => PermissionOutcome::NoResident,
            }
        })
    }

    fn permission_picked(&self, id: &str, permission: &str) {
        if let Some(handle) = self.runs.handle(id) {
            handle.permission_picked(permission);
        }
    }

    fn archive<'a>(&'a self, gate: &'a SpawnGate, id: &'a str) -> BoxFuture<'a, Result<ArchiveCleanup, String>> {
        Box::pin(async move {
            let _permit = gate.permit().await;
            if let Some(handle) = self.runs.handle(id) {
                if droppen_provider::has_work_in_flight(Some(&handle.state())) {
                    return Err("cannot archive while an Antigravity turn is in progress".to_string());
                }
                handle.shutdown().await;
            }
            let transcripts = crate::sessions::store(&self.runs.host.paths);
            let Some(src) = transcripts.locate_flat(id).await else {
                return Err("session not found".to_string());
            };
            let dst = transcripts
                .flat_archived_file(id)
                .ok_or_else(|| "invalid session id".to_string())?;
            archive_file(&src, &dst)
                .await
                .map_err(|e| format!("cannot archive Antigravity session: {e}"))?;
            Ok(ArchiveCleanup::default())
        })
    }

    fn unarchive<'a>(&'a self, gate: &'a SpawnGate, id: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let _permit = gate.permit().await;
            let transcripts = crate::sessions::store(&self.runs.host.paths);
            let Some(src) = transcripts.locate_flat_archived(id).await else {
                return Err("archived session not found".to_string());
            };
            let dst = transcripts
                .flat_file(id)
                .ok_or_else(|| "invalid session id".to_string())?;
            unarchive_file(&src, &dst)
                .await
                .map_err(|e| format!("cannot restore Antigravity session: {e}"))?;
            Ok(())
        })
    }
}
