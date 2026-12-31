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
mod mcp;
pub mod models;
pub mod quota;
#[cfg(test)]
mod quota_tests;
pub mod sessions;
#[cfg(any(test, feature = "test-support"))]
pub mod testing;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use droppen_accounts::store::AccountProvider;
use droppen_acp::acp_base_env;
use droppen_acp::client::FsGuard;
use droppen_acp::conn::Opened;
use droppen_acp::launch::{launch_acp, LaunchSpec, StartedAcp};
use droppen_acp::mcp::McpNoticeTracker;
use droppen_acp::option_cache::{Offered, OptionCache};
use droppen_acp::runtime::Transcript;
use droppen_acp::store::{archive_file, is_same_hard_linked_file, unarchive_file};
use droppen_acp::transcript::{has_conversation, read_latest_header, Record};
use droppen_base::process_env::{clean_env_bare, Env};
use droppen_instance::paths::Paths;
use droppen_provider::children::ProcessTableCache;
use droppen_provider::common::{new_uuid, session_workdir, QueueOutcome, ResidentState};
use droppen_provider::idle_exit::IdlePolicyOverride;
use droppen_provider::models::{StartedOn, TURBO_PERMISSION};
use droppen_provider::{
    require_provider, AccountChoice, ArchiveCleanup, Capabilities, DriverStatesBuilder, InjectError, InjectionRegistry, PermissionOutcome,
    PermissionReply, Placement, Provider, ProviderRuns, Run, RunHost, SendOptions, SendTo, Sent, SpawnDecoration, SpawnGate, StartAt,
};
use droppen_sessions::{Injection, Source};
use futures_util::future::BoxFuture;
use tokio::sync::{mpsc, oneshot};

use crate::driver::{Cmd, Driver, DriverInit, Handle, Message, State};
use crate::models::AgyModels;

/// How long Antigravity may take to start and open a session, as any ACP agent.
pub(crate) const START_TIMEOUT: Duration = droppen_provider::AGENT_START_TIMEOUT;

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

#[cfg(any(test, feature = "test-support"))]
fn agy_program(home: &Path) -> String {
    crate::testing::agy_bin_override(home).unwrap_or_else(|| "agy".to_string())
}

#[cfg(not(any(test, feature = "test-support")))]
fn agy_program(_home: &Path) -> String {
    "agy".to_string()
}

/// What a session says when Antigravity answered it has no such conversation
/// and it went on in a new one ([`droppen_acp::conn::refused_reopen`]).
const NEW_CONVERSATION: &str = "Antigravity has no record of this session's conversation (it may belong to another account), \
so the session goes on in a new one: the agent does not have the earlier context.";

/// Spawn `agy` with `spec` in `workdir`.
pub(crate) async fn launch_agy(spec: &AgyLaunchSpec, workdir: &Path, paths: &Paths) -> Result<StartedAcp, InjectError> {
    let mut base_env: Env = clean_env_bare();
    let mut fallback: Env = acp_base_env(&paths.home);
    for (k, v) in &spec.env {
        base_env.insert(k.clone(), v.clone());
        fallback.insert(k.clone(), v.clone());
    }
    let program = agy_program(&paths.home);
    launch_acp(LaunchSpec {
        label: "`agy`",
        program: &program,
        args: &spec.args,
        workdir,
        base_env,
        fallback_env: Some(fallback),
        not_found_error: Some("the `agy` CLI is not on PATH; install Antigravity CLI 1.5.26+ first"),
        install_hint: None,
        guard: FsGuard::of(paths),
    })
    .await
}

/// [`launch_agy`], for a process that reopens a conversation: whether what
/// it replays is kept for the caller ([`droppen_acp::conn::Conn::keep_replay`]).
pub(crate) async fn relaunch_agy(spec: &AgyLaunchSpec, workdir: &Path, paths: &Paths, keep_replay: bool) -> Result<StartedAcp, InjectError> {
    let mut started = launch_agy(spec, workdir, paths).await?;
    started.conn.keep_replay(keep_replay);
    Ok(started)
}

/// Live Antigravity sessions and per-login option cache.
pub struct AgyRuns {
    /// Shared provider host (accounts, quota, alerts, paths).
    pub host: Arc<RunHost>,
    /// Server-injected per-session spawn decorations (host & extra MCP servers).
    pub(crate) decoration: Arc<dyn SpawnDecoration>,
    pub(crate) handles: Mutex<HashMap<String, Handle>>,
    mcp_noticed: McpNoticeTracker,
    options_cache: OptionCache,
    idle_exit_override: IdlePolicyOverride,
    pub(crate) process_cache: ProcessTableCache,
    #[cfg(test)]
    driver_starts: Mutex<Option<Arc<testing::StartHold>>>,
    #[cfg(test)]
    cold_open_hooks: testing::ColdOpenTestHooks,
}

impl AgyRuns {
    /// Construct a new Antigravity run registry on `host` with `decoration`.
    pub fn new(host: Arc<RunHost>, decoration: Arc<dyn SpawnDecoration>) -> Arc<Self> {
        Arc::new(Self {
            host,
            decoration,
            handles: Mutex::new(HashMap::new()),
            mcp_noticed: McpNoticeTracker::new(),
            options_cache: OptionCache::new(),
            idle_exit_override: IdlePolicyOverride::from_env(),
            process_cache: ProcessTableCache::default(),
            #[cfg(test)]
            driver_starts: Mutex::new(None),
            #[cfg(test)]
            cold_open_hooks: testing::ColdOpenTestHooks::default(),
        })
    }

    #[cfg(test)]
    pub(crate) fn pause_next_send_before_gate(&self) -> testing::TestPauseControl {
        self.cold_open_hooks.pause_next_send_before_gate()
    }

    #[cfg(test)]
    pub(crate) fn pause_next_cold_open_before_transcript(&self) -> testing::TestPauseControl {
        self.cold_open_hooks.pause_next_cold_open_before_transcript()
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
                    .probe_options(scratch.path(), START_TIMEOUT, Duration::from_secs(5), "Antigravity", |s| {
                        self.host.redact(s)
                    })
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

    #[cfg(test)]
    pub(crate) fn has_mcp_notices(&self, id: &str) -> bool {
        self.mcp_noticed.contains_session(id)
    }

    #[cfg(test)]
    pub(crate) fn set_idle_override(&self, value: Option<Option<Duration>>) {
        self.idle_exit_override.set(value);
    }

    /// Hold every session driver started from now on before it takes its
    /// first command, until the hold returned lets it go.
    #[cfg(test)]
    pub(crate) fn hold_driver_starts(&self) -> Arc<testing::StartHold> {
        let hold = Arc::new(testing::StartHold::new());
        *self.driver_starts.lock().unwrap_or_else(|e| e.into_inner()) = Some(hold.clone());
        hold
    }

    #[cfg(test)]
    pub(crate) async fn at_driver_start(&self) {
        let hold = self.driver_starts.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(hold) = hold {
            hold.hold().await;
        }
    }

    /// Start a brand-new Antigravity session, resolving its account via the
    /// rotation pool when no explicit account was named.
    ///
    /// The session's place is taken under the spawn gate, with its first
    /// message in it, and Antigravity started and the session opened outside
    /// the gate, as a reopened session's is: opening one can take minutes,
    /// which no other start, send or archive waits for, whatever becomes of
    /// the request that asked for it.
    pub async fn start_session(self: &Arc<Self>, gate: &SpawnGate, cwd: &str, text: &str, options: &SendOptions) -> Result<String, InjectError> {
        let permit = gate.permit().await;
        let account_id = self.host.resolve_account(AccountProvider::Agy, options, None).await?;
        let session_id = new_uuid();
        let msg = Message {
            pinned_account: true,
            ..build_message(text, options, account_id.clone())
        };
        let (placeholder, answer) = self.placeholder(&session_id, msg, options.placement());
        #[cfg(test)]
        self.host.step("agent placeholder", Source::Agy, Some(&session_id));
        drop(permit);

        let turbo = options.permission.as_deref() == Some(TURBO_PERMISSION);
        let workdir = session_workdir(&self.host.paths, Some(cwd));
        self.open_new_session(&session_id, workdir, account_id, turbo, placeholder).await?;
        match answer.await {
            Ok(sent) => sent.map(|_| session_id),
            Err(_) => Err(InjectError::message("session driver stopped")),
        }
    }

    /// Start Antigravity for the new session `session_id` on `account_id`
    /// and open it, in `placeholder`'s place. Not under the spawn gate.
    async fn open_new_session(
        self: &Arc<Self>,
        session_id: &str,
        workdir: PathBuf,
        account_id: Option<String>,
        turbo: bool,
        placeholder: Placeholder,
    ) -> Result<Handle, InjectError> {
        let spec = AgyLaunchSpec::resolve(&self.host, account_id.as_deref(), turbo).await?;
        let launch = || launch_agy(&spec, &workdir, &self.host.paths);
        let started = launch().await?;
        let request = self.open_request(session_id, &workdir, None).await;
        let (started, opened) = self.open_in(started, request, launch).await?;

        let setup = async {
            let transcripts = crate::sessions::store(&self.host.paths);
            tokio::fs::create_dir_all(transcripts.dir())
                .await
                .map_err(|e| InjectError::Internal(format!("cannot create agy-sessions directory: {e}")))?;
            let transcript_path = transcripts
                .flat_file(session_id)
                .ok_or_else(|| InjectError::Internal("generated invalid session id".into()))?;
            let transcript = Transcript::open(&transcript_path)
                .await
                .map_err(|e| InjectError::Internal(format!("cannot open session transcript: {e}")))?;
            if let Some(acc) = account_id.as_deref() {
                self.host
                    .accounts
                    .bind_session_account(session_id, Some(acc), AccountProvider::Agy)
                    .await?;
            }
            Ok::<Transcript, InjectError>(transcript)
        };
        let mut transcript = match setup.await {
            Ok(transcript) => transcript,
            Err(error) => {
                started.end().await;
                return Err(error);
            }
        };

        let mut records = vec![Record::Session {
            id: session_id,
            agent: crate::mcp::AGENT_ID,
            agent_session_id: &opened.id,
            cwd: &workdir.to_string_lossy(),
        }
        .stamped()];
        if let Some(notice) = self.mcp_notice(session_id, &opened.dropped) {
            records.push(Record::McpNotice(&notice).stamped());
        }
        transcript.append(&records).await;

        Ok(self.spawn_driver(SpawnDriverArgs {
            session_id: session_id.to_owned(),
            workdir,
            transcript,
            started,
            opened,
            account_id,
            turbo,
            placeholder,
        }))
    }

    /// Send a message to an existing Antigravity session, reopening it via
    /// `session/load` if its process is not currently resident.
    pub async fn send_to_session(self: &Arc<Self>, gate: &SpawnGate, id: &str, text: &str, options: &SendOptions) -> Result<Sent, InjectError> {
        let explicit_account = match &options.account {
            AccountChoice::Account(acc) => {
                let launch = self.host.accounts.account_env(acc).await?;
                require_provider(&launch, AccountProvider::Agy)?;
                self.host.accounts.bind_session_account(id, Some(acc), AccountProvider::Agy).await?;
                Some(acc.clone())
            }
            AccountChoice::Local => {
                let local_id = self.host.accounts.local_account_id(AccountProvider::Agy);
                self.host
                    .accounts
                    .bind_session_account(id, local_id.as_deref(), AccountProvider::Agy)
                    .await?;
                local_id
            }
            _ => None,
        };

        if let Some(handle) = self.handle(id) {
            let msg = build_message(text, options, explicit_account.clone());
            if let Ok(answer) = handle.hand_over(msg, options.placement()) {
                #[cfg(test)]
                self.host.step("agent message handed over", Source::Agy, Some(id));
                if let Ok(result) = answer.await {
                    return result;
                }
            }
        }

        #[cfg(test)]
        self.cold_open_hooks.wait_send_before_gate().await;

        for _ in 0..5 {
            let permit = gate.permit().await;
            if let Some(handle) = self.handle(id) {
                // Release SpawnGate before awaiting the driver so a concurrent
                // respawn inside the driver cannot deadlock on SpawnGate.
                drop(permit);
                let msg = build_message(text, options, explicit_account.clone());
                if let Ok(answer) = handle.hand_over(msg, options.placement()) {
                    #[cfg(test)]
                    self.host.step("agent message handed over", Source::Agy, Some(id));
                    if let Ok(result) = answer.await {
                        return result;
                    }
                }
                continue;
            }

            // The session's place is taken under the gate, with this message
            // first in it, and the session opened outside the gate: a reload
            // replays the whole history, and may be made again in a new
            // process, which no other start waits for. A message sent
            // meanwhile goes behind this one; an archive finds the session
            // starting, or this message on its way. The account it opens on
            // is settled first, and this message runs on it, the machine's
            // own login included: one sent meanwhile may bind the session to
            // another, which it then switches to for that one.
            // Verify under the spawn gate that the transcript is still active
            // before lazily binding a resume account or inserting a placeholder.
            let transcript_path = self.locate_active_agy(id).await?;
            let account_id = match explicit_account.clone() {
                Some(account) => Some(account),
                None => self.resolve_resume_account(id).await?,
            };
            let msg = Message {
                pinned_account: true,
                ..build_message(text, options, account_id.clone())
            };
            let cold_qid = msg.id.clone();
            self.host.pending().record(&cold_qid, Source::Agy, id, &msg.text);
            let (mut placeholder, answer) = self.placeholder(id, msg, options.placement());
            placeholder.cold_qid = Some(cold_qid.clone());
            #[cfg(test)]
            self.host.step("agent placeholder", Source::Agy, Some(id));
            drop(permit);
            if let Err(error) = self.cold_open_session(id, transcript_path, options, account_id, placeholder).await {
                self.host.note_receipt(Source::Agy, id, &cold_qid, droppen_sessions::delivery::ReceiptStatus::Failed);
                return Err(error);
            }
            if let Ok(result) = answer.await {
                return result;
            }
        }
        Err(InjectError::message("session driver stopped"))
    }

    async fn locate_active_agy(&self, id: &str) -> Result<PathBuf, InjectError> {
        let store = crate::sessions::store(&self.host.paths);
        if let Some(path) = store.locate_flat(id).await {
            return Ok(path);
        }
        if store.locate_flat_archived(id).await.is_some() {
            return Err(InjectError::message("Antigravity session is archived; unarchive it before sending a message"));
        }
        Err(InjectError::message("Antigravity session not found"))
    }

    /// Resolve the account for a cold-resumed Antigravity session, lazily
    /// binding legacy unbound sessions onto the Antigravity `Local` account
    /// when one exists so rests and quota readings follow its UUID.
    async fn resolve_resume_account(&self, id: &str) -> Result<Option<String>, InjectError> {
        if let Some(bound) = self.host.accounts.session_account_id_for(id, AccountProvider::Agy).await {
            return Ok(Some(bound));
        }
        let Some(local_id) = self.host.accounts.local_account_id(AccountProvider::Agy) else {
            return Ok(None);
        };
        self.host.accounts.bind_session_account(id, Some(&local_id), AccountProvider::Agy).await?;
        Ok(Some(local_id))
    }

    /// Take session `id`'s place in the map for a process about to start
    /// ([`Placeholder`]), with `message` first in it: one sent once the place
    /// is taken goes behind it. Under the spawn gate. The driver's answer to
    /// `message` comes on the receiver returned.
    fn placeholder(
        self: &Arc<Self>,
        id: &str,
        message: Message,
        placement: Placement,
    ) -> (Placeholder, oneshot::Receiver<Result<Sent, InjectError>>) {
        let (tx, cmds) = mpsc::unbounded_channel();
        let state = Arc::new(Mutex::new(State {
            preparing: true,
            ..State::default()
        }));
        let handle = Handle::new(tx, state.clone());
        // In line before the place is in the map, so first. A channel whose
        // other end is still here takes it; were it refused, the answer would
        // end at once and the message be sent again, as when a driver stops.
        let answer = handle.hand_over(message, placement).unwrap_or_else(|_| oneshot::channel().1);
        self.handles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.to_owned(), handle.clone());
        self.host.announce(Source::Agy, id);
        let placeholder = Placeholder {
            runs: self.clone(),
            id: id.to_owned(),
            handle,
            state,
            cmds: Some(cmds),
            cold_qid: None,
        };
        (placeholder, answer)
    }

    /// Start Antigravity for session `id` on `account_id` and reopen it, or
    /// open it anew when its agent will not, in `placeholder`'s place. Not
    /// under the spawn gate.
    async fn cold_open_session(
        self: &Arc<Self>,
        id: &str,
        transcript_path: PathBuf,
        options: &SendOptions,
        account_id: Option<String>,
        placeholder: Placeholder,
    ) -> Result<Handle, InjectError> {
        let header = read_latest_header(&transcript_path)
            .await
            .ok_or_else(|| InjectError::message("unreadable Antigravity session header"))?;
        let workdir = session_workdir(&self.host.paths, header.cwd.as_deref());
        let turbo = options.permission.as_deref().or(options.picks.permission.as_deref()) == Some(TURBO_PERMISSION);

        let spec = AgyLaunchSpec::resolve(&self.host, account_id.as_deref(), turbo).await?;
        // A reopened conversation's replay only goes into a transcript with
        // none of it (`append_replay_if_empty`): one that has it lets it go.
        let keep_replay = !has_conversation(&transcript_path).await;
        let launch = || relaunch_agy(&spec, &workdir, &self.host.paths, keep_replay);
        let started = launch().await?;

        // Try reopening the native session; if the account changed while idle
        // and no longer holds that native session id, restart a fresh `agy`
        // process with a fresh `open_request` (including a fresh MCP lease) and
        // record `SessionSwitch`.
        let (started, opened, switched) = if let Some(prev_agent_sid) = header.agent_session_id.as_deref() {
            let request = self.open_request(id, &workdir, Some(prev_agent_sid)).await;
            match self.open_in(started, request, launch).await {
                Ok((started, opened)) => (started, opened, false),
                // Not Antigravity saying it has no such conversation: it ran
                // out of time, exited, stopped reading, or failed to load one
                // it may well have. A new conversation now would put this
                // one's context out of reach for good, so the session keeps it
                // and this send fails; the next reopens it.
                Err(error) if !droppen_acp::conn::refused_reopen(&error) => {
                    tracing::warn!(session = %id, %error, "Antigravity did not reopen the session's conversation; keeping it for the next try");
                    return Err(error);
                }
                Err(_) => {
                    tracing::info!(session = %id, "Antigravity has no record of the session's conversation; starting a new one");
                    let fresh = launch().await?;
                    let fresh_request = self.open_request(id, &workdir, None).await;
                    let (fresh, opened) = self.open_in(fresh, fresh_request, launch).await?;
                    (fresh, opened, true)
                }
            }
        } else {
            let request = self.open_request(id, &workdir, None).await;
            let (started, opened) = self.open_in(started, request, launch).await?;
            (started, opened, false)
        };

        #[cfg(test)]
        self.cold_open_hooks.wait_cold_open_before_transcript().await;

        let mut transcript = match Transcript::open_existing(&transcript_path).await {
            Ok(transcript) => transcript,
            Err(e) => {
                started.end().await;
                return Err(if e.kind() == std::io::ErrorKind::NotFound {
                    InjectError::message("Antigravity session transcript is missing")
                } else {
                    InjectError::Internal(format!("cannot open session transcript: {e}"))
                });
            }
        };

        if switched {
            let switch = Record::SessionSwitch {
                agent_session_id: &opened.id,
                account_id: account_id.as_deref(),
            }
            .stamped();
            let notice = Record::Notice { message: NEW_CONVERSATION }.stamped();
            transcript.append(&[switch, notice]).await;
        }
        transcript.append_replay_if_empty(&opened.replay).await;
        if let Some(notice) = self.mcp_notice(id, &opened.dropped) {
            transcript.append(&[Record::McpNotice(&notice).stamped()]).await;
        }

        Ok(self.spawn_driver(SpawnDriverArgs {
            session_id: id.to_owned(),
            workdir,
            transcript,
            started,
            opened,
            account_id,
            turbo,
            placeholder,
        }))
    }

    fn spawn_driver(self: &Arc<Self>, args: SpawnDriverArgs) -> Handle {
        let SpawnDriverArgs {
            session_id,
            workdir,
            transcript,
            started,
            opened,
            account_id,
            turbo,
            placeholder,
        } = args;

        let opened_state = State::opened(opened.options, opened.modes, opened.available_models, turbo, account_id.clone());
        // The message that opened the session, and those sent while it did,
        // are in its channel already, in the order they came: the driver
        // takes them first. Starting still, until it takes the first
        // ([`Driver::run`]).
        let (handle, state, cmds, cold_qid) = {
            let mut placeholder = placeholder;
            let cmds = placeholder.cmds.take().expect("a placeholder is taken over once");
            *placeholder.state.lock().unwrap_or_else(|e| e.into_inner()) = State {
                preparing: true,
                ..opened_state
            };
            (placeholder.handle.clone(), placeholder.state.clone(), cmds, placeholder.cold_qid.take())
        };
        let mcp_refresh = handle.mcp_refresh();

        let runs_weak = Arc::downgrade(self);
        let remove_id = session_id.clone();
        let own_state = state.clone();
        let on_exit = Box::new(move || {
            if let Some(runs) = runs_weak.upgrade() {
                let mut handles = runs.handles.lock().unwrap_or_else(|e| e.into_inner());
                if handles.get(&remove_id).is_some_and(|h| h.shares(&own_state)) {
                    handles.remove(&remove_id);
                }
            }
        });

        let driver = Driver::new(DriverInit {
            session_id,
            agent_session_id: opened.id,
            workdir,
            transcript,
            host: self.host.clone(),
            runs: Arc::downgrade(self),
            state,
            cmds,
            started,
            account_id,
            turbo,
            mcp_lease: opened.lease,
            mcp_refresh,
            cold_qid,
            on_exit,
        });
        tokio::spawn(driver.run());
        handle
    }
}

struct SpawnDriverArgs {
    session_id: String,
    workdir: PathBuf,
    transcript: Transcript,
    started: StartedAcp,
    opened: Opened,
    account_id: Option<String>,
    turbo: bool,
    /// The place the session's handle took while it opened, with the message
    /// that opened it first in its channel.
    placeholder: Placeholder,
}

/// The place of a session being reopened, in [`AgyRuns::handles`] while its
/// agent starts: the session reads as starting, the message that reopens it
/// is first in line, one sent meanwhile waits behind it, an archive finds it
/// busy, and no second start begins for it. Its driver takes it over
/// ([`AgyRuns::spawn_driver`]). Dropped before then — the open failed, or was
/// given up on — it goes, and the messages that waited on it with it, each
/// then sent again as it would have been.
struct Placeholder {
    runs: Arc<AgyRuns>,
    id: String,
    handle: Handle,
    state: Arc<Mutex<State>>,
    cmds: Option<mpsc::UnboundedReceiver<Cmd>>,
    cold_qid: Option<String>,
}

impl Drop for Placeholder {
    fn drop(&mut self) {
        if self.cmds.is_none() {
            return;
        }
        let mut handles = self.runs.handles.lock().unwrap_or_else(|e| e.into_inner());
        if handles.get(&self.id).is_some_and(|handle| handle.shares(&self.state)) {
            handles.remove(&self.id);
            drop(handles);
            self.runs.host.announce(Source::Agy, &self.id);
        }
    }
}

fn build_message(text: &str, options: &SendOptions, account: Option<String>) -> Message {
    let picked = |v: &Option<String>| v.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    let explicit_permission = picked(&options.permission);
    Message {
        id: options.message_id.clone().unwrap_or_else(new_uuid),
        text: text.to_string(),
        images: options.images.clone(),
        files: options.files.clone(),
        model: picked(&options.model).or_else(|| picked(&options.picks.model)),
        effort: picked(&options.effort).or_else(|| picked(&options.picks.effort)),
        explicit_permission: explicit_permission.is_some(),
        permission: explicit_permission.or_else(|| picked(&options.picks.permission)),
        account,
        pinned_account: false,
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

    fn record_lost_messages<'a>(&'a self, session_id: &'a str, message: &'a str) -> BoxFuture<'a, ()> {
        let store = crate::sessions::store(&self.host.paths);
        Box::pin(async move { droppen_acp::runtime::append_active_error(&store, session_id, message).await })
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
        let runs = AgyRuns::new(registry.host.clone(), registry.decoration.clone());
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

    fn purge_archived<'a>(
        &'a self,
        gate: &'a SpawnGate,
        paths: &'a droppen_instance::paths::Paths,
        cutoff_ms: i64,
    ) -> BoxFuture<'a, droppen_sessions::Purged> {
        Box::pin(async move {
            let skip = |id: &str| droppen_provider::has_work_in_flight(self.resident(id).as_ref());
            crate::sessions::purge_archived(gate, paths, cutoff_ms, &skip).await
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
        let handles: Vec<Handle> = self.runs.handles.lock().unwrap_or_else(|e| e.into_inner()).values().cloned().collect();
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
            let busy = || "cannot archive while an Antigravity turn is in progress".to_string();
            // Phase 1: check busy and ask the driver to stop under SpawnGate,
            // then drop the gate BEFORE awaiting teardown so an in-flight
            // `Driver::respawn` cannot deadlock on SpawnGate.
            let permit = gate.permit().await;
            let stopping = match self.runs.handle(id) {
                Some(handle) if droppen_provider::has_work_in_flight(Some(&handle.state())) => {
                    return Err(busy());
                }
                Some(handle) => handle.request_idle_shutdown(),
                None => None,
            };
            drop(permit);

            if let Some(rx) = stopping {
                // `Ok(false)` means the driver became busy before stopping;
                // `Err(_)` means the driver already exited on its own.
                if !rx.await.unwrap_or(true) {
                    return Err(busy());
                }
            }

            // Phase 2: re-acquire SpawnGate, verify no concurrent send started
            // a new live process, move the transcript, and clear notice dedup.
            let _permit = gate.permit().await;
            if self.runs.handle(id).is_some() {
                return Err(busy());
            }
            let transcripts = crate::sessions::store(&self.runs.host.paths);
            let Some(src) = transcripts.locate_flat(id).await else {
                return Err("session not found".to_string());
            };
            let dst = transcripts.flat_archived_file(id).ok_or_else(|| "invalid session id".to_string())?;
            archive_file(&src, &dst)
                .await
                .map_err(|e| format!("cannot archive Antigravity session: {e}"))?;
            self.runs.clear_mcp_notices(id);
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
            let dst = transcripts.flat_file(id).ok_or_else(|| "invalid session id".to_string())?;
            match tokio::fs::try_exists(&dst).await {
                Ok(true) if !is_same_hard_linked_file(&src, &dst).await => {
                    return Err("Antigravity session is already active".to_string());
                }
                Ok(_) => {}
                Err(e) => return Err(format!("cannot restore Antigravity session: {e}")),
            }
            // Clear any dangerous permission from the archived transcript and
            // stored picks before moving the file back to active so restored
            // sessions start from a safe mode without affecting refused
            // unarchives or picks made immediately after unarchive.
            Transcript::clear_dangerous_permission(&src).await;
            if let Some(picks) = self.runs.host.picks.get() {
                picks.clear_permission(Source::Agy, id);
            }
            unarchive_file(&src, &dst).await.map_err(|e| {
                if e.kind() == std::io::ErrorKind::AlreadyExists {
                    "Antigravity session is already active".to_string()
                } else {
                    format!("cannot restore Antigravity session: {e}")
                }
            })?;
            Ok(())
        })
    }

    fn renew_extra_mcp<'a>(&'a self, gate: &'a SpawnGate, agents: &'a [String]) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let _permit = gate.permit().await;
            if agents.is_empty() || agents.iter().any(|agent| agent == crate::mcp::AGENT_ID) {
                self.runs.refresh_mcp();
            }
        })
    }
}
