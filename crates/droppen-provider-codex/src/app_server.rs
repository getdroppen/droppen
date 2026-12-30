//! A Codex App Server per session, connected over the restart-safe session shim.
//!
//! Only explicit turn/completed notifications end a turn. Steer is acknowledged
//! by turn/steer, never implemented by killing the CLI. The journal checkpoints
//! the output cursor and outstanding request IDs together; replay can therefore
//! finish an acknowledged delivery without ever submitting it twice.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::Value;
#[cfg(test)]
use tokio::io::AsyncBufReadExt;
use tokio::sync::{mpsc, oneshot};

use droppen_accounts::store::AccountProvider;
#[cfg(test)]
use droppen_base::process_env::clean_env_bare;
#[cfg(test)]
use droppen_base::process_env::AGENTS_CONFIG_ENV;
#[cfg(test)]
use droppen_base::process_env::{AGENTS_SCHEDULES_ENV, AGENTS_TOKEN_ENV, AGENTS_URL_ENV};
use droppen_base::procs;
use droppen_base::time::iso8601;
use droppen_sessions::{Injection, InjectionRunState, Source};

use droppen_provider::common::{busy_message, new_uuid, session_workdir, Phase, QueueOutcome, ResidentState, CHAT_SYSTEM_PROMPT};
use droppen_provider::gate::{ClaimError, SessionLease, SpawnGate};
#[cfg(test)]
use droppen_provider::StdioMcpServer;
use droppen_provider::{
    require_provider, runs, shim, Capabilities, DriverStatesBuilder, InjectError, InjectionRegistry, PermissionOutcome, PermissionReply, Placement,
    Provider, ProviderRuns, Run, RunHost, SendOptions, SendTo, Sent, SpawnDecoration, SpawnPermit, StartAt, WrittenAt,
};

mod approval;
mod archive;
mod codex_config;
mod driver;
mod driver_io;
mod handle;
mod handshake;
mod lifecycle;
mod mcp;
mod protocol;
#[cfg(test)]
mod tests;

use handle::{app_server_record, Cmd, Delivery, DeliveryRecord, Message, Stop, IDLE_CLOSE_GRACE, IDLE_TERM_GRACE, RETIRE_EXIT_WAIT, RPC_TIMEOUT};
pub(crate) use handle::{thread_settings, CodexAccount, CodexRun, ForceKillReply, Handle, RetirePhase, RetireSignal, State};
use lifecycle::claim_refusal;
#[cfg(test)]
use lifecycle::retire;
#[cfg(test)]
use mcp::{codex_mcp_args, toml_string, write_codex_mcp_config};
pub(crate) use protocol::codex_permission_flags;

use driver::Driver;
#[cfg(test)]
use protocol::message;
use protocol::{prepare_message, write, Request, ThreadArchiveParams, TurnInterruptParams, OVERSIZED_MESSAGE_ERROR};

/// Codex, as the provider registry knows it.
pub struct Codex {
    /// Its sessions' app servers.
    runs: Arc<CodexRuns>,
    /// Its CLI's models.
    models: crate::models::CodexModels,
}

impl Codex {
    /// Codex, its runs on `registry`'s host.
    pub fn new(registry: Arc<InjectionRegistry>) -> Self {
        let models = crate::models::CodexModels::new(registry.host.paths.clone()).with_runs(registry.host.clone());
        Self {
            runs: CodexRuns::new(registry.host.clone(), registry.decoration.clone(), registry.instance.mcp_configs()),
            models,
        }
    }

    /// Its runs, for a test that checks whose they are.
    #[cfg(test)]
    pub(crate) fn runs(&self) -> &Arc<CodexRuns> {
        &self.runs
    }
}

/// Codex's runs: the app server behind each session. Kept here rather than
/// on the host they run on, whose shared parts — the paths, the runs
/// journal, the feeds — they reach through it.
pub(crate) struct CodexRuns {
    /// What they run on.
    host: Arc<RunHost>,
    /// Server-injected spawn decorations (including `droppen-agents` MCP).
    decoration: Arc<dyn SpawnDecoration>,
    /// Instance-private directory holding `0600` per-app-server MCP credential
    /// files (`codex-<shim-id>.json`).
    mcp_configs_dir: PathBuf,
    /// The app server behind each session, by session id.
    codex_servers: Mutex<HashMap<String, Handle>>,
    /// Explicit override for post-turn idle grace (`None` reads live
    /// `scope::PREFS`; `Some(None)` disables; `Some(Some(d))` overrides base grace).
    idle_exit_override: droppen_provider::idle_exit::IdlePolicyOverride,
    /// Shared process snapshot + MCP config cache for fail-closed non-MCP
    /// descendant detection.
    process_cache: std::sync::RwLock<Arc<droppen_provider::children::ProcessTableCache>>,
    /// How long idle retirement waits after closing stdin before sending `SIGTERM` (ms).
    close_grace_ms: std::sync::atomic::AtomicU64,
    /// How long idle retirement waits after `SIGTERM` before giving up (ms, no `SIGKILL`).
    retire_term_grace_ms: std::sync::atomic::AtomicU64,
    #[cfg(test)]
    drop_pid_token_for_test: std::sync::atomic::AtomicBool,
}

impl CodexRuns {
    /// None yet, on `host`.
    pub(crate) fn new(host: Arc<RunHost>, decoration: Arc<dyn SpawnDecoration>, mcp_configs_dir: PathBuf) -> Arc<Self> {
        let runs = Arc::new(Self {
            host,
            decoration,
            mcp_configs_dir,
            codex_servers: Mutex::new(HashMap::new()),
            idle_exit_override: droppen_provider::idle_exit::IdlePolicyOverride::from_env(),
            process_cache: std::sync::RwLock::new(Arc::new(droppen_provider::children::ProcessTableCache::default())),
            close_grace_ms: std::sync::atomic::AtomicU64::new(droppen_provider::env_ms("DROPPEN_CLOSE_GRACE_MS", IDLE_CLOSE_GRACE).as_millis() as u64),
            retire_term_grace_ms: std::sync::atomic::AtomicU64::new(
                droppen_provider::env_ms("DROPPEN_RETIRE_TERM_GRACE_MS", IDLE_TERM_GRACE).as_millis() as u64,
            ),
            #[cfg(test)]
            drop_pid_token_for_test: std::sync::atomic::AtomicBool::new(false),
        });
        runs
    }

    pub(crate) fn close_grace(&self) -> Duration {
        Duration::from_millis(self.close_grace_ms.load(std::sync::atomic::Ordering::Relaxed))
    }

    pub(crate) fn retire_term_grace(&self) -> Duration {
        Duration::from_millis(self.retire_term_grace_ms.load(std::sync::atomic::Ordering::Relaxed))
    }

    #[cfg(test)]
    pub(crate) fn set_retire_graces(&self, close: Duration, term: Duration) {
        self.close_grace_ms.store(close.as_millis() as u64, std::sync::atomic::Ordering::Relaxed);
        self.retire_term_grace_ms
            .store(term.as_millis() as u64, std::sync::atomic::Ordering::Relaxed);
    }

    /// Current effective post-turn idle grace for Codex session `id`.
    pub(crate) fn effective_idle_grace(&self, id: &str) -> Option<Duration> {
        self.idle_exit_override.effective_grace(&self.host.paths, Source::Codex, id)
    }

    /// Process-level `DROPPEN_RESIDENT_IDLE_MS` override, if any.
    pub(crate) fn idle_env_override(&self) -> Option<Option<Duration>> {
        self.idle_exit_override.get()
    }

    #[cfg(test)]
    pub(crate) fn set_idle_override(&self, value: Option<Option<Duration>>) {
        self.idle_exit_override.set(value);
    }

    pub(crate) fn process_cache(&self) -> Arc<droppen_provider::children::ProcessTableCache> {
        self.process_cache.read().expect("process_cache poisoned").clone()
    }

    #[cfg(test)]
    pub(crate) fn set_process_cache_for_test(&self, cache: droppen_provider::children::ProcessTableCache) {
        *self.process_cache.write().expect("process_cache poisoned") = Arc::new(cache);
    }

    #[cfg(test)]
    pub(crate) fn set_drop_pid_token_for_test(&self, drop_token: bool) {
        self.drop_pid_token_for_test.store(drop_token, std::sync::atomic::Ordering::Relaxed);
    }

    /// Best-effort cleanup of the per-app-server `0600` MCP credentials file
    /// once its `codex app-server` process has exited or been archived.
    pub(crate) fn remove_mcp_config(&self, shim_id: Option<&str>) {
        if let Some(shim_id) = shim_id {
            let _ = std::fs::remove_file(self.mcp_configs_dir.join(format!("codex-{shim_id}.json")));
        }
    }
}

impl ProviderRuns for CodexRuns {
    fn source(&self) -> Source {
        Source::Codex
    }

    fn host(&self) -> &Arc<RunHost> {
        &self.host
    }

    fn add_to(&self, states: &mut DriverStatesBuilder) {
        self.codex_driver_states(states);
    }

    fn cli_name(&self) -> &'static str {
        "codex"
    }

    fn readable(&self, record: &runs::RunRecord) -> bool {
        record.clone().decode::<CodexRun>().is_ok()
    }

    /// An app server's: its queue and replay checkpoint.
    fn holds_state(&self, record: &runs::RunRecord) -> bool {
        record.clone().decode::<CodexRun>().is_ok_and(|record| record.payload.codex.is_some())
    }

    fn dead(&self, record: runs::RunRecord) {
        if let Ok(record) = record.decode::<CodexRun>() {
            self.codex_dead(record);
        }
    }

    fn attach(self: Arc<Self>, record: runs::RunRecord, _sidecars: shim::Sidecars, link: shim::Link, lease: SessionLease) {
        match record.decode::<CodexRun>() {
            Ok(record) => {
                let (mcp_lease, mcp_refresh) = match record.shim.as_deref() {
                    Some(shim_id) if !record.payload.codex.as_ref().is_some_and(|s| s.archived) => {
                        self.rehydrate_codex_mcp_lease(&record.session_id, shim_id, record.payload.chat)
                    }
                    _ => (None, false),
                };
                self.codex_attached(record, link, lease, None, true, mcp::DriverMcp::new(mcp_lease, mcp_refresh));
            }
            // Only a record it could read is handed over (`readable`).
            Err(error) => tracing::warn!(%error, "a run record cannot be read; that run will not be adopted"),
        }
    }

    fn was_cut_short<'a>(&'a self, record: &'a runs::RunRecord) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            match crate::sessions::codex::find_codex_session(&self.host.paths, &record.session_id).await {
                None => true,
                // Codex reads `Idle` for a transcript nothing has touched
                // lately, which after a long outage is every transcript. That
                // makes the answer conservative rather than wrong: silence,
                // where claude would have said something.
                Some(session) => session.status == droppen_sessions::SessionStatus::Running,
            }
        })
    }

    fn last_write<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Option<Instant>> {
        Box::pin(async move {
            let session = crate::sessions::codex::find_codex_session(&self.host.paths, id).await?;
            // The row names the plain rollout; on disk it may be compressed.
            let (file, _) = droppen_sessions::compressed::locate(std::path::Path::new(&session.file_path))
                .await
                .ok()?;
            file.written_at().await
        })
    }

    fn permission_holders(&self) -> Vec<String> {
        self.codex_permission_holders()
    }

    fn mcp_config_names(&self, record: &runs::RunRecord) -> Vec<String> {
        record.shim.as_deref().map(|shim| vec![format!("codex-{shim}.json")]).unwrap_or_default()
    }
}

/// A Codex row put in a journal as Codex reads and writes it, for the
/// server's tests of each CLI's rows side by side. The row's type stays this
/// crate's own: outside it, a test hands the row over as text.
#[cfg(any(test, feature = "test-support"))]
pub trait CodexRowsExt {
    /// Add `row`, read as a Codex run. Panics if it is not one.
    fn add_codex_row(&self, row: &str);
}

#[cfg(any(test, feature = "test-support"))]
impl CodexRowsExt for runs::RunsFile {
    fn add_codex_row(&self, row: &str) {
        self.add(serde_json::from_str::<runs::RunRecord<CodexRun>>(row).expect("a Codex row"));
    }
}

impl Provider for Codex {
    fn source(&self) -> Source {
        Source::Codex
    }

    /// MCP tool-call approvals (`mcpServer/elicitation/request`) are bridged
    /// into Droppen's permission prompt queue in `read-only` and
    /// `workspace-write` modes; shell, patch, and other interactive requests
    /// remain refused.
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            questions: false,
            permissions: true,
            chats: true,
            chat_attachments: true,
            chat_inline_attachments: true,
            schedules: true,
            rotations: false,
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
        _gate: &'a SpawnGate,
        paths: &'a droppen_instance::paths::Paths,
        cutoff_ms: i64,
    ) -> BoxFuture<'a, droppen_sessions::Purged> {
        Box::pin(async move {
            let skip = |id: &str| droppen_provider::has_work_in_flight(self.resident(id).as_ref());
            crate::sessions::purge::purge_archived(paths, cutoff_ms, &skip).await
        })
    }
}

impl Run for Codex {
    fn send<'a>(&'a self, gate: &'a SpawnGate, to: SendTo<'a>) -> BoxFuture<'a, Result<Sent, InjectError>> {
        Box::pin(async move {
            let SendTo { id, cwd, text, options } = to;
            // Resolved before anything is built, exactly as claude's send does: an
            // account that cannot be read must not reach a spawn.
            let account = self.codex_account(Some(id), options).await?;
            self.runs
                .codex_deliver(gate, Some(id), cwd, text, options, account)
                .await
                .map(|(_, sent)| sent)
        })
    }

    fn start<'a>(&'a self, gate: &'a SpawnGate, at: StartAt<'a>) -> BoxFuture<'a, Result<String, InjectError>> {
        Box::pin(async move {
            let StartAt { cwd, text, options } = at;
            let account = self.codex_account(None, options).await?;
            let account_id = account.as_ref().map(|account| account.id.clone());
            let (id, _) = self.runs.codex_deliver(gate, None, Some(cwd), text, options, account).await?;
            // Codex has one config root and no way to isolate it, so ownership of a
            // thread is a record rather than a path — written the moment the CLI tells us
            // which thread it actually made. A failure here costs the session its
            // ownership (it lists as external) and nothing else, so it is logged rather
            // than turned into a refusal of a run that has already started.
            if let Err(error) = crate::sessions::codex::CodexSessions.record_owned(&self.runs.host.paths, &id).await {
                tracing::error!(session = %id, %error, "cannot record this codex session as ours; it will list as external");
            }
            // Written beside the ownership record and for the same reason: the thread id
            // does not exist until `thread/start` answers, and the next message has to
            // find the same login this one ran under.
            if let Some(account_id) = account_id {
                if let Err(error) = self
                    .runs
                    .host
                    .accounts
                    .bind_session_account(&id, Some(&account_id), AccountProvider::Codex)
                    .await
                {
                    tracing::error!(session = %id, %error, "cannot bind this codex session to its account; the next message will fall back to the default");
                }
            }
            Ok(id)
        })
    }

    fn injection(&self, id: &str) -> Option<Injection> {
        self.runs.codex_injection(id)
    }

    fn resident(&self, id: &str) -> Option<ResidentState> {
        self.runs.codex_handle(id).filter(|h| h.visible()).map(|h| h.state())
    }

    /// The schedule waits for the run to finish: whether it is still running
    /// is the whole question asked of codex.
    fn schedule_busy(&self, id: &str) -> Option<&'static str> {
        self.injection(id)
            .is_some_and(|i| i.state == InjectionRunState::Running)
            .then_some("the previous run has not finished")
    }

    fn drop_queued<'a>(&'a self, id: &'a str, qid: &'a str) -> BoxFuture<'a, QueueOutcome> {
        Box::pin(self.runs.codex_queue_action(id, qid, false))
    }

    fn steer_queued<'a>(&'a self, id: &'a str, qid: &'a str) -> BoxFuture<'a, QueueOutcome> {
        Box::pin(self.runs.codex_queue_action(id, qid, true))
    }

    fn respond_permission<'a>(
        &'a self,
        id: &'a str,
        request_id: &'a str,
        reply: PermissionReply,
        by: Option<String>,
    ) -> BoxFuture<'a, PermissionOutcome> {
        Box::pin(self.runs.codex_respond_permission(id, request_id, reply, by))
    }

    /// Codex takes a mode with the next turn, so a pick changes nothing in a
    /// running app server — but it can rename what it runs: see
    /// [`Cmd::PermissionPicked`].
    fn permission_picked(&self, id: &str, permission: &str) {
        if let Some(handle) = self.runs.codex_handle(id).filter(Handle::alive) {
            handle.permission_picked(permission);
        }
    }

    /// The app server, when one is running; nothing, when the list still shows
    /// a handle whose process is gone, because `codex_dead` already closed that
    /// turn as failed and removed its runs entry, so nothing is left to stop;
    /// otherwise a `codex exec` run adopted from the previous server.
    fn interrupt(&self, id: &str) -> bool {
        if let Some(handle) = self.runs.codex_handle(id).filter(Handle::alive) {
            return handle.interrupt();
        }
        if self.runs.codex_handle(id).is_some_and(|handle| handle.visible()) {
            return false;
        }
        self.runs.host.interrupt_legacy(&*self.runs, id)
    }

    // Through the session's app server, or `codex archive` when it has none:
    // the archive is codex's own, so the Codex app sees it too.
    fn archive<'a>(&'a self, gate: &'a SpawnGate, id: &'a str) -> BoxFuture<'a, Result<droppen_provider::ArchiveCleanup, String>> {
        Box::pin(async move {
            self.runs
                .archive_codex(gate, id)
                .await
                .map_err(|error| format!("codex archive failed: {error}"))
        })
    }

    // Restore an archived thread through `codex unarchive`.
    fn unarchive<'a>(&'a self, gate: &'a SpawnGate, id: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            self.runs
                .unarchive_codex(gate, id)
                .await
                .map_err(|error| format!("codex archive failed: {error}"))
        })
    }

    fn renew_extra_mcp<'a>(&'a self, gate: &'a SpawnGate, agents: &'a [String]) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if agents.is_empty() || agents.iter().any(|agent| agent == mcp::CODEX_AGENT_ID) {
                let _permit = gate.permit().await;
                self.runs.refresh_mcp();
            }
        })
    }
}

impl Codex {
    /// Which account a codex spawn runs under, and what it puts into it.
    ///
    /// The same three-state resolution `claude_code::resident::ClaudeCodeRuns::resume_claude_env` does, and for the same
    /// reason: `accountId: null` is "the machine's own codex login" even when a
    /// default is configured, absent is "whatever this thread is already bound to",
    /// and a named account both wins and is written down.
    ///
    /// `None` is the answer for a machine with no codex accounts, and it is the
    /// answer that matters most: it must produce the bare spawn — no extra argv,
    /// no extra environment, codex's own `~/.codex/auth.json` and nothing else.
    async fn codex_account(&self, id: Option<&str>, options: &SendOptions) -> Result<Option<CodexAccount>, InjectError> {
        let bound = match id {
            Some(id) => self.runs.host.accounts.session_account_id_for(id, AccountProvider::Codex).await,
            None => None,
        };
        let mut chosen = self.runs.host.resolve_account(AccountProvider::Codex, options, bound.as_deref()).await?;
        // Lazily bind legacy unbound Codex sessions onto the Codex Local
        // account when one exists so rests and limit events follow its UUID.
        if chosen.is_none()
            && id.is_some()
            && matches!(
                options.account,
                droppen_provider::AccountChoice::Unset | droppen_provider::AccountChoice::Local
            )
        {
            chosen = self.runs.host.accounts.local_account_id(AccountProvider::Codex);
        }
        let Some(account_id) = chosen else { return Ok(None) };
        let launch = self.runs.host.accounts.account_env(&account_id).await?;
        require_provider(&launch, AccountProvider::Codex)?;
        // Persist explicit re-bindings and lazy legacy bindings so subsequent
        // turns and limit records consistently reference the same account UUID.
        if let Some(id) = id {
            if Some(account_id.as_str()) != bound.as_deref() {
                self.runs
                    .host
                    .accounts
                    .bind_session_account(id, Some(&account_id), AccountProvider::Codex)
                    .await?;
            }
        }
        Ok(Some(CodexAccount { id: account_id, launch }))
    }
}

#[cfg(test)]
mod mcp_tests;
