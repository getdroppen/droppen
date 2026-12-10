//! Extra MCP server renewal and hardened process respawn for Antigravity
//! (`agy`) session drivers.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use droppen_acp::protocol::{category, option_for};
use droppen_acp::transcript::Record;
use droppen_provider::InjectError;
use droppen_sessions::Source;
use tokio::sync::mpsc;

use super::{Cmd, Driver, Handle, CONFIG_TIMEOUT, TURBO_FLAG, TURBO_MODE};
use crate::{launch_agy, AgyLaunchSpec};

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
    /// Whether this process must be refreshed for extra MCP servers: either a
    /// configuration change flagged `mcp_refresh`, or its current proxy-token
    /// lease exceeded the 72h renewal grace.
    pub(super) fn mcp_due(&self) -> bool {
        self.mcp_refresh.load(Ordering::Acquire) || self.mcp_lease.as_ref().is_some_and(|lease| lease.expired())
    }

    /// Loop-level MCP renewal check. If the driver is idle, MCP renewal is due,
    /// and no agent-started terminal is running, atomically retire via
    /// [`Driver::leave_if_idle`] and return `false` so the driver exits cleanly.
    /// Returns `true` to keep the driver running.
    pub(super) fn try_renew_mcp(&mut self) -> bool {
        if self.is_idle_for_retirement()
            && self.mcp_due()
            && !self.client.has_running_terminals()
            && self.leave_if_idle()
        {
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
    /// Acquires `SpawnGate` to mark `preparing = true` (preventing concurrent
    /// archive from observing a false idle state), immediately releases the
    /// gate via `ungate()`, tears down the old process and immediately drops
    /// `self.mcp_lease` (invalidating old bridge nonces), then launches and
    /// opens the replacement with fresh host + extra MCP servers.
    ///
    /// When `keep_preparing` is `true` (called from `pump`), `state.preparing`
    /// remains `true` on `Ok(())` until `pump` finishes `configure_turn` and
    /// transitions to `active = true`. If replacement fails after the old
    /// process has been killed, `self.fatal` is set to `true` so the driver
    /// exits cleanly rather than lingering as a zombie.
    pub(super) async fn respawn(
        &mut self,
        next_account: Option<String>,
        next_turbo: bool,
        new_native_session: bool,
        keep_preparing: bool,
    ) -> Result<(), InjectError> {
        let Some(runs) = self.runs.upgrade() else {
            return Err(InjectError::message("Antigravity provider shut down"));
        };
        // Clear refresh flag before reading the current extra-MCP set so any
        // change arriving while `respawn` runs re-arms `mcp_refresh`.
        self.mcp_refresh.store(false, Ordering::Release);

        // Preserve non-Turbo permission mode across respawn so `session/load`
        // resetting the agent's mode does not silently revert the user's pick.
        let prior_mode = if !next_turbo && !self.turbo {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            droppen_acp::options::current_mode(&guard.options, guard.modes.as_ref())
        } else {
            None
        };

        // Resolve launch spec before killing the old process so an invalid
        // account binding fails cleanly without leaving a dead process.
        let launch_spec = AgyLaunchSpec::resolve(&self.host, next_account.as_deref(), next_turbo).await?;

        // Mark `preparing = true` under `SpawnGate`, then ungate immediately so
        // slow child teardown/launch never blocks unrelated spawns or archive.
        let gate = self.host.spawn_gate();
        let mut permit = match &gate {
            Some(gate) => Some(gate.permit().await),
            None => None,
        };
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.preparing = true;
        }
        self.host.announce(Source::Agy, &self.session_id);
        if let Some(permit) = permit.as_mut() {
            permit.ungate();
        }

        self.cancel_all_permissions().await;
        self.client.kill_all();
        self.conn.close().await;
        self.process.kill().await;
        // Drop the old process's lease immediately so its proxy nonces expire
        // as soon as the old process is terminated.
        self.mcp_lease = None;

        let reopen_id = (!new_native_session).then_some(self.agent_session_id.as_str());
        let launch = || launch_agy(&launch_spec, &self.workdir, &self.host.paths);
        let reopened = async {
            let started = launch().await?;
            let request = runs.open_request(&self.session_id, &self.workdir, reopen_id).await;
            runs.open_in(started, request, launch).await
        }
        .await;
        drop(permit);

        let (started, opened) = match reopened {
            Ok(pair) => pair,
            Err(error) => {
                self.fatal = true;
                if !keep_preparing {
                    self.state.lock().unwrap_or_else(|e| e.into_inner()).preparing = false;
                }
                return Err(error);
            }
        };

        let (perms_tx, perms_rx) = mpsc::unbounded_channel();
        started.client.attach_permissions(perms_tx);

        let turbo_changed = next_turbo != self.turbo;
        self.process = started.process;
        self.stderr = started.stderr;
        self.client = started.client;
        self.conn = started.conn;
        self.perms_rx = perms_rx;
        self.agent_session_id = opened.id.clone();
        self.account_id = next_account.clone();
        self.turbo = next_turbo;
        self.mcp_lease = opened.lease;
        self.idle_guard.reset_for_respawn();
        self.idle_since = Instant::now();

        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.options = opened.options;
            guard.modes = opened.modes;
            guard.available_models = opened.available_models;
            guard.turbo = next_turbo;
            guard.account_id = next_account.clone();
        }

        // Restore permission mode: Turbo uses legacy `set_mode("auto")`, while
        // non-Turbo reuses `set_category_option` (falling back to `set_mode`).
        if next_turbo {
            let _ = tokio::time::timeout(CONFIG_TIMEOUT, self.conn.set_mode(&self.agent_session_id, TURBO_MODE)).await;
        } else if let Some(mode) = prior_mode {
            let has_mode_option = option_for(
                &self.state.lock().unwrap_or_else(|e| e.into_inner()).options,
                category::MODE,
            )
            .is_some();
            if has_mode_option {
                if let Err(error) = self.set_category_option(category::MODE, "permission mode", &mode).await {
                    let said = self.host.redact(&error.to_string());
                    self.append_records(&[Record::Error { message: &said }.stamped()]).await;
                }
            } else {
                let current_legacy = self
                    .state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .modes
                    .as_ref()
                    .map(|modes| modes.current_mode_id.clone());
                if current_legacy.as_deref() != Some(mode.as_str())
                    && matches!(
                        tokio::time::timeout(CONFIG_TIMEOUT, self.conn.set_mode(&self.agent_session_id, &mode)).await,
                        Ok(Ok(()))
                    )
                {
                    let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    let super::State { options, modes, .. } = &mut *guard;
                    droppen_acp::options::apply_current_mode_change(options, modes, &mode);
                }
            }
        }

        let mut records = self.translator.flush();
        if new_native_session {
            records.push(
                Record::SessionSwitch {
                    agent_session_id: &opened.id,
                    account_id: next_account.as_deref(),
                }
                .stamped(),
            );
        }
        if turbo_changed {
            records.push(
                Record::Turbo {
                    on: next_turbo,
                    flag: TURBO_FLAG,
                    mode: next_turbo.then_some(TURBO_MODE),
                }
                .stamped(),
            );
        }
        for notice in runs.mcp_notices(&self.session_id, &opened.dropped, &opened.unsupported) {
            records.push(Record::McpNotice(&notice).stamped());
        }
        if !records.is_empty() {
            self.append_records(&records).await;
        }

        if !keep_preparing {
            self.state.lock().unwrap_or_else(|e| e.into_inner()).preparing = false;
        }
        self.host.poke_feed(Source::Agy, &self.session_id);
        self.host.announce(Source::Agy, &self.session_id);
        Ok(())
    }
}
