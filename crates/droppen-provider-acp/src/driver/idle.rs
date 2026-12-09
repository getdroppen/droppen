//! An idle ACP session's process ending on its own ([`Driver::try_idle_exit`]).

use std::time::Instant;

use droppen_sessions::Source;

use super::{Driver, Record};

impl Driver {
    /// Next wakeup time for the post-turn idle-exit timer.
    ///
    /// Wakes immediately on `policy_rx.changed()`, and caps idle sleeps at 30s
    /// when no env override is active so cross-process `config.db` edits take
    /// effect within ~30–60s without per-session SQLite polling (N5 + R3-E).
    pub(super) fn next_idle_deadline(&self, idle_since: Instant) -> Option<tokio::time::Instant> {
        if !self.idle() || self.state.preparing {
            return None;
        }
        self.idle_guard.next_deadline(
            idle_since,
            self.runs.effective_idle_grace(&self.id),
            self.runs.idle_env_override(),
        )
    }

    /// Check whether this idle ACP agent may retire now; if so, remove its
    /// handle atomically, notify status tracking (`Alerts::retired`), shut
    /// down gracefully without clearing Turbo, and return `true`.
    pub(super) async fn try_idle_exit(&mut self, idle_since: &mut Instant) -> bool {
        self.idle_guard.clear_backoff();
        if !self.idle() || self.state.preparing {
            self.idle_guard.clear_child_block();
            return false;
        }
        let Some(after) = self.runs.effective_idle_grace(&self.id) else {
            return false;
        };
        if idle_since.elapsed() < after {
            return false;
        }
        if self.client.has_running_terminals() {
            self.idle_guard.note_async_guard_blocked();
            *idle_since = Instant::now();
            return false;
        }
        // L12 + R3-D: acquire the shared idle-retirement permit BEFORE running
        // async MCP/TOML/ps probes so a large batch of idle sessions staggers
        // cleanly without a probe storm; dropped immediately if a guard blocks.
        let Some(_retire_permit) = self.idle_guard.try_acquire_retire_permit(&self.runs.host, &self.id) else {
            return false;
        };
        let pid = self.process.pid().unwrap_or(0);
        // M3 + L11: include workspace `.mcp.json`, known user-level MCP configs
        // for preset agents (Gemini, Antigravity, Claude, Codex), and
        // host-injected MCP servers (`McpSpec::from_stdio_server`).
        let home = &self.runs.host.paths.home;
        let json_files = vec![
            self.workdir.join(".mcp.json"),
            home.join(".gemini").join("settings.json"),
            home.join(".gemini").join("antigravity").join("mcp_config.json"),
            home.join(".claude.json"),
            home.join(".config").join("claude").join("mcp.json"),
        ];
        let mut extra_specs: Vec<droppen_provider::children::McpSpec> = self
            .runs
            .decoration
            .mcp_servers(Source::Acp, &self.id)
            .await
            .iter()
            .chain(&self.runs.decoration.extra_mcp_specs(&self.agent.id).await)
            .map(droppen_provider::children::McpSpec::from_stdio_server)
            .collect();
        let codex_toml = home.join(".codex").join("config.toml");
        extra_specs.extend(droppen_provider::children::collect_codex_toml_mcp_specs(codex_toml).await);
        let descendants = droppen_provider::children::list_non_mcp_descendants_since(
            &self.runs.process_cache,
            pid,
            json_files,
            &extra_specs,
            *idle_since,
        )
        .await;
        let mut ceiling_notice = None;
        if !self.idle_guard.check_children(
            descendants,
            self.runs.child_block_max_hold(),
            "ACP agent",
            &self.id,
            |notice| ceiling_notice = Some(notice),
        ) {
            *idle_since = Instant::now();
            return false;
        }
        if let Some(notice) = ceiling_notice {
            self.transcript.append(&[Record::Notice { message: &notice }.stamped()]).await;
            self.runs.host.record_notice(Source::Acp, &self.id, notice);
        }
        if !self.leave_if_idle() {
            return false;
        }
        tracing::info!(
            session = %self.id,
            agent = %self.agent.id,
            idle_for = ?idle_since.elapsed(),
            "retiring an idle ACP agent"
        );
        self.exit().await;
        self.runs.host.announce(Source::Acp, &self.id);
        true
    }
}
