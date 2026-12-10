//! Idle retirement and atomic handle removal ([`Driver::leave_if_idle`],
//! [`Driver::try_idle_retire`]) for Antigravity (`agy`) sessions.

use std::time::Instant;

use droppen_acp::transcript::Record;
use droppen_sessions::Source;

use super::Driver;

impl Driver {
    /// Whether this driver has no in-flight turn, no preparing respawn/turn,
    /// no queued messages, no active rate-limit hold, and no open permissions.
    pub(super) fn is_idle_for_retirement(&self) -> bool {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.in_flight.is_none()
            && !state.active
            && !state.preparing
            && state.queue.is_empty()
            && self.hold.is_none()
            && self.pending_permissions.is_empty()
    }

    /// Next wakeup deadline for the post-turn idle-retirement timer.
    pub(super) fn next_idle_deadline(&self) -> Option<tokio::time::Instant> {
        if !self.is_idle_for_retirement() {
            return None;
        }
        let (grace, env_override) = match self.runs.upgrade() {
            Some(runs) => (runs.effective_idle_grace(&self.session_id), runs.idle_env_override()),
            None => {
                let ov = droppen_provider::idle_exit::env_override();
                (
                    droppen_provider::idle_exit::effective_grace(&self.host.paths, ov, Source::Agy, &self.session_id),
                    ov,
                )
            }
        };
        self.idle_guard.next_deadline(self.idle_since, grace, env_override)
    }

    /// Atomically verify idle (no work, queue, hold, pending permission, or
    /// unread inbox/permission/agent events), close the command channel, remove
    /// our handle from `AgyRuns::handles`, and notify status tracking outside
    /// the handles lock. Returns `false` if work arrived concurrently.
    pub(super) fn leave_if_idle(&mut self) -> bool {
        let Some(runs) = self.runs.upgrade() else {
            self.cmds.close();
            return true;
        };
        let claimed = {
            let mut handles = runs.handles.lock().unwrap_or_else(|e| e.into_inner());
            if !self.is_idle_for_retirement()
                || !self.cmds.is_empty()
                || !self.perms_rx.is_empty()
                || !self.conn.events.is_empty()
            {
                false
            } else {
                self.cmds.close();
                if handles.get(&self.session_id).is_some_and(|h| h.shares(&self.state)) {
                    handles.remove(&self.session_id);
                }
                true
            }
        };
        if !claimed {
            return false;
        }
        if let Some(alerts) = self.host.alerts.get() {
            alerts.retired(Source::Agy, &self.session_id);
        }
        true
    }

    /// Check whether this idle Antigravity process may retire now. Exempts
    /// workspace `.mcp.json`, Antigravity's own `mcp_config.json`, host MCP
    /// servers (`droppen-agents`), and extra MCP bridge processes scoped to
    /// `"agy"` so MCP bridges never falsely block idle retirement.
    pub(super) async fn try_idle_retire(&mut self) -> bool {
        if !self.is_idle_for_retirement() {
            self.idle_guard.on_busy();
            return false;
        }
        let grace = self
            .runs
            .upgrade()
            .and_then(|r| r.effective_idle_grace(&self.session_id))
            .or_else(|| {
                droppen_provider::idle_exit::effective_grace(
                    &self.host.paths,
                    droppen_provider::idle_exit::env_override(),
                    Source::Agy,
                    &self.session_id,
                )
            });
        let Some(after) = grace else {
            self.idle_guard.clear_child_block();
            return false;
        };
        if self.idle_since.elapsed() < after {
            return false;
        }
        self.idle_guard.clear_backoff();
        let Some(_permit) = self.idle_guard.try_acquire_retire_permit(&self.host, &self.session_id) else {
            return false;
        };
        if self.client.has_running_terminals() {
            self.idle_guard.note_async_guard_blocked();
            self.idle_since = Instant::now();
            return false;
        }
        let Some(pid) = self.process.pid() else {
            return self.leave_if_idle();
        };
        let Some(runs) = self.runs.upgrade() else {
            return self.leave_if_idle();
        };
        let home = &self.host.paths.home;
        let json_files = vec![
            self.workdir.join(".mcp.json"),
            home.join(".gemini").join("antigravity").join("mcp_config.json"),
        ];
        let extra_specs: Vec<droppen_provider::children::McpSpec> = runs
            .decoration
            .mcp_servers(Source::Agy, &self.session_id)
            .await
            .iter()
            .chain(&runs.decoration.extra_mcp_specs(crate::mcp::AGENT_ID).await)
            .map(droppen_provider::children::McpSpec::from_stdio_server)
            .collect();
        let descendants = droppen_provider::children::list_non_mcp_descendants_since(
            &runs.process_cache,
            pid,
            json_files,
            &extra_specs,
            self.idle_since,
        )
        .await;
        let mut ceiling_notice = None;
        if !self.idle_guard.check_children(
            descendants,
            droppen_provider::idle_exit::child_block_max_hold(),
            "Antigravity agent",
            &self.session_id,
            |notice| ceiling_notice = Some(notice),
        ) {
            self.idle_since = Instant::now();
            return false;
        }
        if let Some(notice) = ceiling_notice {
            self.transcript.append(&[Record::Notice { message: &notice }.stamped()]).await;
            self.host.record_notice(Source::Agy, &self.session_id, notice);
        }
        self.leave_if_idle()
    }
}
