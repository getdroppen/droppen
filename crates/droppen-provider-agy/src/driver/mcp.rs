//! Extra MCP server renewal and hardened process respawn for Antigravity
//! (`agy`) session drivers.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use droppen_acp::client::{Client, IncomingPermission};
use droppen_acp::conn::{Conn, Opened};
use droppen_acp::launch::StartedAcp;
use droppen_acp::protocol::{category, option_for};
use droppen_acp::runtime::{Process, StderrTail};
use droppen_acp::transcript::Record;
use droppen_base::time::iso8601;
use droppen_provider::{InjectError, McpLease};
use droppen_sessions::{Injection, InjectionRunState, Source};
use tokio::sync::mpsc;

use super::{Cmd, ConfigError, Driver, Handle, Message, CONFIG_TIMEOUT, TURBO_FLAG, TURBO_MODE};
use crate::{launch_agy, AgyLaunchSpec, AgyRuns};

/// Failure returned by [`Driver::respawn`] distinguishing process-open failures
/// from post-open permission-mode restoration failures.
pub(super) enum RespawnError {
    Open(InjectError),
    RestoreConfig { err: ConfigError, prior_mode: Option<String> },
}

impl RespawnError {
    pub(super) fn message(&self) -> String {
        match self {
            Self::Open(err) => err.to_string(),
            Self::RestoreConfig { err, .. } => err.message(),
        }
    }
}

/// Live child-process handles replaced as one unit on every [`Driver::respawn`].
pub(super) struct AgyRuntime {
    pub(super) process: Process,
    pub(super) stderr: StderrTail,
    pub(super) client: Arc<Client>,
    pub(super) conn: Conn,
    pub(super) perms_rx: mpsc::UnboundedReceiver<IncomingPermission>,
    generation: u64,
}

impl AgyRuntime {
    pub(super) fn from_started(started: StartedAcp) -> Self {
        Self::with_generation(started, 0)
    }

    fn with_generation(started: StartedAcp, generation: u64) -> Self {
        let (perms_tx, perms_rx) = mpsc::unbounded_channel();
        started.client.attach_permissions(perms_tx);
        Self {
            process: started.process,
            stderr: started.stderr,
            client: started.client,
            conn: started.conn,
            perms_rx,
            generation,
        }
    }
}

/// Extra-MCP renewal state held by a live [`Driver`]: current proxy-token lease
/// and the cross-task refresh flag set by [`Handle::refresh_mcp`].
pub(super) struct McpRenewal {
    lease: Option<Arc<dyn McpLease>>,
    refresh: Arc<AtomicBool>,
}

impl McpRenewal {
    pub(super) fn new(lease: Option<Arc<dyn McpLease>>, refresh: Arc<AtomicBool>) -> Self {
        Self { lease, refresh }
    }

    /// Whether extra MCP servers must be renewed (config changed or 72h lease
    /// grace elapsed).
    pub(super) fn due(&self) -> bool {
        self.refresh.load(Ordering::Acquire) || self.lease.as_ref().is_some_and(|lease| lease.expired())
    }

    pub(super) fn clear_refresh(&self) {
        self.refresh.store(false, Ordering::Release);
    }

    pub(super) fn drop_lease(&mut self) {
        self.lease = None;
    }

    pub(super) fn set_lease(&mut self, lease: Option<Arc<dyn McpLease>>) {
        self.lease = lease;
    }
}

impl Handle {
    /// Notify the driver that instance extra MCP servers changed: an idle
    /// session with no running terminals exits immediately; a busy or held
    /// session respawns with `session/load` before its next turn (or exits once
    /// idle with an empty queue).
    pub(crate) fn refresh_mcp(&self) {
        self.mcp_refresh.store(true, Ordering::Release);
        let _ = self.tx.send(Cmd::Woken);
    }

    /// Clone the refresh flag shared with the driver.
    pub(crate) fn mcp_refresh(&self) -> Arc<AtomicBool> {
        self.mcp_refresh.clone()
    }
}

impl Driver {
    /// Whether this process must be refreshed for extra MCP servers.
    pub(super) fn mcp_due(&self) -> bool {
        self.mcp.due()
    }

    /// Loop-level MCP renewal check. If the driver is idle, MCP renewal is due,
    /// and no agent-started terminal is running, atomically retire via
    /// [`Driver::leave_if_idle`] and return `false` so the driver exits cleanly.
    pub(super) fn try_renew_mcp(&mut self) -> bool {
        if self.is_idle_for_retirement() && self.mcp_due() && !self.runtime.client.has_running_terminals() && self.leave_if_idle() {
            tracing::info!(
                session = %self.session_id,
                "retiring idle Antigravity agent to refresh extra MCP servers"
            );
            return false;
        }
        true
    }

    /// Restart the underlying `agy acp` process for account rotation, Turbo
    /// toggle, or extra-MCP refresh.
    ///
    /// Resolves `AgyLaunchSpec` before clearing `mcp_refresh` or killing the
    /// old process so an invalid account binding never drops a pending MCP
    /// refresh or kills a live process. Acquires `SpawnGate` to mark
    /// `preparing = true` and immediately `ungate()`s before tearing down the
    /// old process, dropping `mcp.lease`, and opening the replacement.
    pub(super) async fn respawn(
        &mut self,
        next_account: Option<String>,
        next_turbo: bool,
        new_native_session: bool,
        keep_preparing: bool,
    ) -> Result<(), RespawnError> {
        let prior_mode = self.prior_non_turbo_mode(next_turbo);
        self.respawn_with_prior_mode(next_account, next_turbo, new_native_session, keep_preparing, prior_mode)
            .await
    }

    pub(super) async fn respawn_with_prior_mode(
        &mut self,
        next_account: Option<String>,
        next_turbo: bool,
        new_native_session: bool,
        keep_preparing: bool,
        prior_mode: Option<String>,
    ) -> Result<(), RespawnError> {
        let Some(runs) = self.runs.upgrade() else {
            return Err(RespawnError::Open(InjectError::message("Antigravity provider shut down")));
        };
        let launch_spec = AgyLaunchSpec::resolve(&self.host, next_account.as_deref(), next_turbo)
            .await
            .map_err(RespawnError::Open)?;

        // Clear refresh flag only after `resolve` succeeds and before reading
        // `open_request` so concurrent config changes during respawn re-arm it.
        self.mcp.clear_refresh();

        let gate = self.host.spawn_gate();
        let mut permit = match &gate {
            Some(gate) => Some(gate.permit().await),
            None => None,
        };
        self.state.lock().unwrap_or_else(|e| e.into_inner()).preparing = true;
        self.host.announce(Source::Agy, &self.session_id);
        if let Some(permit) = permit.as_mut() {
            permit.ungate();
        }

        self.teardown_runtime().await;
        let reopen_id = (!new_native_session).then_some(self.agent_session_id.as_str());
        let reopened = self.reopen_process(&runs, &launch_spec, reopen_id).await;
        drop(permit);

        let (started, opened) = match reopened {
            Ok(pair) => pair,
            Err(error) => {
                self.fatal = Some(self.host.redact(&error.to_string()));
                if !keep_preparing {
                    self.state.lock().unwrap_or_else(|e| e.into_inner()).preparing = false;
                }
                return Err(RespawnError::Open(error));
            }
        };

        let (dropped, turbo_changed) = self.adopt_respawned(started, opened, next_account, next_turbo);
        if let Err(err) = self.restore_permission_mode(next_turbo, prior_mode.as_deref()).await {
            if !keep_preparing {
                self.state.lock().unwrap_or_else(|e| e.into_inner()).preparing = false;
            }
            return Err(RespawnError::RestoreConfig { err, prior_mode });
        }
        self.append_respawn_records(&runs, new_native_session, turbo_changed, &dropped).await;

        if !keep_preparing {
            self.state.lock().unwrap_or_else(|e| e.into_inner()).preparing = false;
        }
        self.host.poke_feed(Source::Agy, &self.session_id);
        self.host.announce(Source::Agy, &self.session_id);
        Ok(())
    }

    /// Tear down an untrusted child process after a config RPC timeout and
    /// respawn a clean replacement restoring `prior_mode`. Returns `true` when
    /// the replacement is ready to serve queued turns, or sets `self.fatal` and
    /// returns `false` so the driver fails remaining queued messages and exits.
    pub(super) async fn isolate_and_respawn(&mut self, prior_mode: Option<String>) -> bool {
        match self
            .respawn_with_prior_mode(self.account_id.clone(), self.turbo, false, false, prior_mode)
            .await
        {
            Ok(()) => true,
            Err(err) => {
                let reason = self.host.redact(&err.message());
                if self.fatal.is_none() {
                    self.fatal = Some(reason);
                }
                false
            }
        }
    }

    pub(super) fn prior_non_turbo_mode(&self, next_turbo: bool) -> Option<String> {
        if next_turbo || self.turbo {
            return None;
        }
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        droppen_acp::options::current_mode(&guard.options, guard.modes.as_ref())
    }

    pub(super) async fn teardown_runtime(&mut self) {
        self.cancel_all_permissions().await;
        self.runtime.client.kill_all();
        self.runtime.conn.close().await;
        self.runtime.process.kill().await;
        // Invalidate old process's proxy nonces immediately once the old
        // process has terminated.
        self.mcp.drop_lease();
    }

    async fn reopen_process(
        &self,
        runs: &AgyRuns,
        launch_spec: &AgyLaunchSpec,
        reopen_id: Option<&str>,
    ) -> Result<(StartedAcp, Opened), InjectError> {
        let launch = || launch_agy(launch_spec, &self.workdir, &self.host.paths);
        let started = launch().await?;
        let request = runs.open_request(&self.session_id, &self.workdir, reopen_id).await;
        runs.open_in(started, request, launch).await
    }

    fn adopt_respawned(&mut self, started: StartedAcp, opened: Opened, next_account: Option<String>, next_turbo: bool) -> (Vec<String>, bool) {
        let turbo_changed = next_turbo != self.turbo;
        let next_gen = self.runtime.generation.wrapping_add(1);
        self.runtime = AgyRuntime::with_generation(started, next_gen);
        self.turn.clear_interrupt();
        self.agent_session_id = opened.id;
        self.account_id = next_account.clone();
        self.turbo = next_turbo;
        self.mcp.set_lease(opened.lease);
        self.idle.guard.reset_for_respawn();
        self.idle.since = Instant::now();

        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.options = opened.options;
            guard.modes = opened.modes;
            guard.available_models = opened.available_models;
            guard.turbo = next_turbo;
            guard.account_id = next_account;
        }
        (opened.dropped, turbo_changed)
    }

    async fn restore_permission_mode(&mut self, next_turbo: bool, prior_mode: Option<&str>) -> Result<(), ConfigError> {
        if next_turbo {
            return match tokio::time::timeout(CONFIG_TIMEOUT, self.runtime.conn.set_mode(&self.agent_session_id, TURBO_MODE)).await {
                Ok(_) => Ok(()),
                Err(_) => Err(ConfigError::TimedOut("timed out switching Antigravity permission mode".to_string())),
            };
        }
        let Some(mode) = prior_mode else {
            return Ok(());
        };
        let has_mode_option = option_for(&self.state.lock().unwrap_or_else(|e| e.into_inner()).options, category::MODE).is_some();
        if has_mode_option {
            self.set_category_option(category::MODE, "permission mode", mode).await?;
            return Ok(());
        }
        self.set_legacy_mode(mode).await?;
        Ok(())
    }

    pub(super) async fn set_legacy_mode(&mut self, mode: &str) -> Result<bool, ConfigError> {
        let current_legacy = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .modes
            .as_ref()
            .map(|modes| modes.current_mode_id.clone());
        if current_legacy.as_deref() == Some(mode) {
            return Ok(false);
        }
        match tokio::time::timeout(CONFIG_TIMEOUT, self.runtime.conn.set_mode(&self.agent_session_id, mode)).await {
            Ok(Ok(())) => {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let super::State { options, modes, .. } = &mut *guard;
                droppen_acp::options::apply_current_mode_change(options, modes, mode);
                Ok(true)
            }
            Ok(Err(err)) => Err(ConfigError::Rejected(err)),
            Err(_) => Err(ConfigError::TimedOut("timed out switching Antigravity permission mode".to_string())),
        }
    }

    async fn append_respawn_records(&mut self, runs: &AgyRuns, new_native_session: bool, turbo_changed: bool, dropped: &[String]) {
        let mut records = self.translator.flush();
        if new_native_session {
            records.push(
                Record::SessionSwitch {
                    agent_session_id: &self.agent_session_id,
                    account_id: self.account_id.as_deref(),
                }
                .stamped(),
            );
        }
        if turbo_changed {
            records.push(
                Record::Turbo {
                    on: self.turbo,
                    flag: TURBO_FLAG,
                    mode: self.turbo.then_some(TURBO_MODE),
                }
                .stamped(),
            );
        }
        if let Some(notice) = runs.mcp_notice(&self.session_id, dropped) {
            records.push(Record::McpNotice(&notice).stamped());
        }
        if !records.is_empty() {
            self.append_records(&records).await;
        }
    }

    /// Drain any remaining queued messages from `state`, mark non-continuation
    /// receipts as `Failed`, and return the drained entries.
    pub(super) fn drain_queued_messages(&mut self) -> Vec<Message> {
        let dropped: Vec<Message> = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.holding = false;
            std::mem::take(&mut guard.queue).into_iter().collect()
        };
        for msg in &dropped {
            if !msg.is_continuation {
                self.host
                    .note_receipt(Source::Agy, &self.session_id, &msg.id, droppen_sessions::delivery::ReceiptStatus::Failed);
            }
        }
        dropped
    }

    /// Record a transcript error summarizing any queued messages dropped on exit.
    pub(super) async fn append_dropped_queue_error(&mut self, dropped: &[Message], reason: &str) -> Option<String> {
        if dropped.is_empty() {
            return None;
        }
        let user_count = dropped.iter().filter(|m| !m.is_continuation).count().max(1);
        let summary = self.host.redact(&format!(
            "{user_count} queued message(s) were not sent because Antigravity stopped: {reason}"
        ));
        self.append_records(&[Record::Error { message: &summary }.stamped()]).await;
        Some(summary)
    }

    /// Report and drain any queued messages left behind on fatal exit (e.g.
    /// after a failed post-kill respawn), aligned with ACP's `Driver::died`.
    pub(super) async fn fail_remaining_queue(&mut self, reason: &str) {
        let dropped = self.drain_queued_messages();
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.active = false;
            guard.preparing = false;
            guard.turn_started_at = None;
        }
        if let Some(summary) = self.append_dropped_queue_error(&dropped, reason).await {
            let finished_at = iso8601(SystemTime::now());
            {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.injection = Some(Injection::finished(finished_at.clone(), finished_at, Some(summary.clone()), false));
            }
            self.host.poke_feed(Source::Agy, &self.session_id);
            self.notify_turn(InjectionRunState::Failed, Some(summary), false);
        }
        self.cmds.close();
    }
}
