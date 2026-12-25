//! Extra MCP server mounting, renewal, and restart lease rehydration for
//! Claude Code residents.
//!
//! Non-chat Claude residents merge `droppen-agents` and the instance's extra
//! MCP servers (`SpawnDecoration::extra_mcp_servers(Source::Claude, id,
//! "claude")`) into a single `0600` `<instance>/mcp-configs/claude-<shim>.json`
//! passed via `--mcp-config <path>` (never `--strict-mcp-config`, so user and
//! project MCP servers remain intact while enabled Droppen entries take
//! precedence on name collisions).

use std::borrow::Cow;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use serde::{Serialize, Serializer};
use serde_json::Value;

use droppen_base::process_env::MCP_TOKEN_ENV;
use droppen_provider::gate::SessionClaim;
use droppen_provider::{McpLease, StdioMcpServer};
use droppen_sessions::Source;

use super::{ClaudeCodeRuns, Cmd, Driver, Pending, Phase, RetireReason};

/// Agent identifier used in MCP `agents` filters for Claude Code sessions.
pub(super) const CLAUDE_AGENT_ID: &str = "claude";

/// Maximum bytes read from `claude-<shim>.json` when rehydrating leases after
/// a server restart (256 KiB).
const MAX_REHYDRATE_BYTES: u64 = 256 * 1024;

/// Prepared `--mcp-config` file and process-scoped [`McpLease`] for a Claude
/// resident spawn.
#[derive(Default)]
pub(super) struct ClaudeMcpSetup {
    pub(super) config_path: Option<PathBuf>,
    pub(super) lease: Option<Arc<dyn McpLease>>,
}

impl ClaudeCodeRuns {
    /// Merge host-managed (`droppen-agents`) and instance extra MCP servers for
    /// a non-chat Claude resident into its `0600` `claude-<shim_id>.json` file.
    ///
    /// Deliberately infallible like `notify_decorate`: a write failure drops
    /// any newly minted lease and degrades MCP mounting rather than blocking
    /// the session.
    pub(super) async fn prepare_claude_mcp(&self, id: &str, shim_id: &str, chat: bool) -> ClaudeMcpSetup {
        if chat {
            return ClaudeMcpSetup::default();
        }
        let mut servers = self.decoration.mcp_servers(Source::Claude, id).await;
        let extra = self.decoration.extra_mcp_servers(Source::Claude, id, CLAUDE_AGENT_ID).await;
        let mut seen: HashSet<String> = servers.iter().map(|server| server.name.clone()).collect();
        for server in extra.servers {
            if seen.insert(server.name.clone()) {
                servers.push(server);
            }
        }
        if servers.is_empty() {
            return ClaudeMcpSetup::default();
        }
        if let Err(error) = droppen_base::fsutil::ensure_private_dir(&self.mcp_configs_dir) {
            tracing::warn!(session = %id, %error, "cannot secure MCP config directory; skipping Claude MCP config");
            return ClaudeMcpSetup::default();
        }
        let Ok(payload) = serde_json::to_vec(&ClaudeMcpConfig::new(&servers)) else {
            return ClaudeMcpSetup::default();
        };
        let path = self.mcp_configs_dir.join(format!("claude-{shim_id}.json"));
        match droppen_base::fsutil::write_private_reporting_path(&path, &payload) {
            Ok(()) => ClaudeMcpSetup {
                config_path: Some(path),
                lease: extra.lease,
            },
            Err(error) => {
                tracing::warn!(session = %id, %error, "cannot write Claude --mcp-config file; skipping Claude MCP config");
                ClaudeMcpSetup::default()
            }
        }
    }

    /// Re-register the in-memory [`McpLease`] for an adopted Claude resident
    /// from its preserved `0600` `claude-<shim_id>.json` file so an in-flight
    /// session keeps calling `/api/mcp-proxy/{id}` across a Droppen restart.
    ///
    /// Returns `(lease, needs_refresh)`. When the file contains extra MCP
    /// tokens that can no longer be rehydrated (for example, after a server
    /// restart past the token's renewal window), `needs_refresh` is set so the
    /// resident retires when idle or respawns between turns instead of keeping
    /// dead tokens indefinitely.
    pub(super) fn rehydrate_claude_mcp_lease(&self, id: &str, shim_id: &str, chat: bool) -> (Option<Arc<dyn McpLease>>, bool) {
        if chat {
            return (None, false);
        }
        let path = self.mcp_configs_dir.join(format!("claude-{shim_id}.json"));
        let tokens = read_claude_mcp_tokens(&path);
        if tokens.is_empty() {
            return (None, false);
        }
        match self.decoration.rehydrate_mcp_lease(Source::Claude, id, CLAUDE_AGENT_ID, &tokens) {
            Some(lease) => (Some(lease), false),
            None => {
                tracing::info!(
                    session = %id,
                    "cannot rehydrate Claude extra MCP lease from saved config; scheduling refresh"
                );
                (None, true)
            }
        }
    }

    /// Notify every live Claude resident that the instance's extra MCP servers
    /// changed.
    pub(super) fn refresh_mcp(&self) {
        let residents = self.residents.lock().expect("residents poisoned");
        for handle in residents.values() {
            let _ = handle.tx.send(Cmd::RefreshMcp);
        }
    }
}

// No `Debug` derive on these serialization types: `env` entries carry capability tokens.

/// Insertion-ordered JSON object whose duplicate keys replace the first entry
/// in place.
struct OrderedEntries<'a, V>(Vec<(&'a str, V)>);

impl<'a, V> OrderedEntries<'a, V> {
    fn with_capacity(capacity: usize) -> Self {
        Self(Vec::with_capacity(capacity))
    }

    fn insert(&mut self, key: &'a str, value: V) {
        if let Some((_, slot)) = self.0.iter_mut().find(|(existing, _)| *existing == key) {
            *slot = value;
        } else {
            self.0.push((key, value));
        }
    }
}

impl<V: Serialize> Serialize for OrderedEntries<'_, V> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(self.0.iter().map(|(key, value)| (*key, value)))
    }
}

/// Typed payload written to Claude Code's `0600` `--mcp-config` JSON file.
#[derive(Serialize)]
pub(super) struct ClaudeMcpConfig<'a> {
    #[serde(rename = "mcpServers")]
    mcp_servers: OrderedEntries<'a, ClaudeMcpServer<'a>>,
}

#[derive(Serialize)]
struct ClaudeMcpServer<'a> {
    command: Cow<'a, str>,
    args: &'a [String],
    env: OrderedEntries<'a, &'a str>,
}

impl<'a> ClaudeMcpConfig<'a> {
    pub(super) fn new(servers: &'a [StdioMcpServer]) -> Self {
        let mut mcp_servers = OrderedEntries::with_capacity(servers.len());
        for server in servers {
            let mut env = OrderedEntries::with_capacity(server.env.len());
            for (key, value) in &server.env {
                env.insert(key.as_str(), value.as_str());
            }
            mcp_servers.insert(
                server.name.as_str(),
                ClaudeMcpServer {
                    command: server.command.to_string_lossy(),
                    args: &server.args,
                    env,
                },
            );
        }
        Self { mcp_servers }
    }
}

/// Extract `DROPPEN_MCP_TOKEN` values from a private (`0600`)
/// `claude-<shim>.json` file.
pub(super) fn read_claude_mcp_tokens(path: &Path) -> Vec<String> {
    let Ok(buf) = droppen_base::fsutil::read_private_file_bounded(path, MAX_REHYDRATE_BYTES) else {
        return Vec::new();
    };
    let Ok(parsed) = serde_json::from_slice::<Value>(&buf) else {
        return Vec::new();
    };
    let Some(servers) = parsed.get("mcpServers").and_then(Value::as_object) else {
        return Vec::new();
    };
    servers
        .values()
        .filter_map(|entry| {
            entry
                .get("env")
                .and_then(|env| env.get(MCP_TOKEN_ENV))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|token| !token.is_empty())
                .map(str::to_string)
        })
        .collect()
}

impl Driver {
    /// Whether this resident is a tool-less instant chat (never receives MCP
    /// servers).
    fn is_chat(&self) -> bool {
        self.live.as_ref().is_some_and(|fp| fp.chat)
    }

    /// Whether this resident needs a fresh process to pick up updated extra MCP
    /// servers or replace an expired [`McpLease`].
    pub(super) fn mcp_due(&self) -> bool {
        !self.is_chat() && (self.mcp_refresh || self.mcp_lease.as_ref().is_some_and(|lease| lease.expired()))
    }

    /// Handle [`Cmd::RefreshMcp`]: retire immediately if genuinely idle, or
    /// mark for between-turn respawn without disturbing any active turn.
    pub(super) async fn on_refresh_mcp(&mut self) {
        if self.is_chat() || self.retiring {
            return;
        }
        self.mcp_refresh = true;
        self.try_mcp_refresh().await;
    }

    /// Gracefully retire an idle Claude resident when extra MCP servers
    /// changed or its lease expired, without waiting for the idle grace timer.
    ///
    /// Never retires while any turn, queue, steered message, hold, pending
    /// question/permission, background task, scheduled task, or non-MCP child
    /// process is active; in those cases `mcp_refresh` stays set so the
    /// process respawns between turns or retires once idle.
    pub(super) async fn try_mcp_refresh(&mut self) {
        if !self.mcp_due() || self.retiring {
            return;
        }
        let now = Instant::now();
        self.scheduled.prune_expired(now);
        if self.is_busy_for_idle() || self.scheduled.has_active(now) {
            return;
        }
        if self.minding_background().await {
            return;
        }
        if !matches!(self.non_mcp_children().await, Ok(list) if list.is_empty()) {
            return;
        }
        if !self.rx.is_empty() {
            return;
        }
        tracing::info!(session = %self.id, "retiring an idle resident claude to refresh extra MCP servers");
        self.begin_retire(RetireReason::Idle).await;
    }

    /// Called by `pump()` when the queue is empty: move to `Idle` and retire
    /// immediately if an MCP refresh or lease expiry was deferred during the
    /// turn that just ended.
    pub(super) async fn on_idle_pump(&mut self) {
        self.set_phase(Phase::Idle);
        self.try_mcp_refresh().await;
    }

    /// Called by `watchdog()` while idle: retire immediately if an MCP refresh
    /// is due and blocking work has cleared, else run the normal idle timer.
    pub(super) async fn idle_or_mcp_shutdown(&mut self) {
        self.try_mcp_refresh().await;
        if !self.retiring {
            self.idle_shutdown().await;
        }
    }

    /// Between turns with a queued message `next`: if extra MCP servers
    /// changed or the lease expired, respawn Claude before delivering `next`
    /// (waiting politely for background work, just like a settings change).
    ///
    /// Returns `Some(next)` if no respawn occurred and `pump()` should deliver
    /// `next` into the current process; `None` if `next` was parked or handled
    /// via respawn.
    pub(super) async fn maybe_respawn_for_mcp(&mut self, next: Pending) -> Option<Pending> {
        if !self.mcp_due() {
            return Some(next);
        }
        let wanted = match next.recipe.clone().or_else(|| self.recipe.clone()) {
            Some(recipe) => Some(recipe),
            None => self.recipe_for_binding(&next).await,
        };
        let Some(wanted) = wanted else {
            return Some(next);
        };
        if self.minding_background().await && !self.waited_long_enough() {
            tracing::info!(
                session = %self.id,
                tasks = self.background.len(),
                "an MCP refresh is waiting for claude's background work to finish"
            );
            self.queue.push_front(next);
            self.set_awaiting(true);
            self.set_phase(Phase::Idle);
            self.publish();
            return None;
        }
        tracing::info!(session = %self.id, "extra MCP servers changed or lease expired; restarting claude before next turn");
        if self.respawn_for(next, &wanted).await {
            Box::pin(self.pump()).await;
        }
        None
    }

    /// Remove outgoing sidecar files and swap the process-scoped [`McpLease`]
    /// during [`Driver::relink`].
    pub(super) fn swap_mcp_on_relink(&mut self, next_lease: Option<Arc<dyn McpLease>>) {
        let _ = std::fs::remove_file(self.sidecars.exit());
        let _ = std::fs::remove_file(self.sidecars.stderr());
        self.runs.remove_mcp_config(Some(self.sidecars.id()));
        self.mcp_lease = next_lease;
        self.mcp_refresh = false;
    }

    /// Drop the process-scoped [`McpLease`] and delete `claude-<shim>.json`
    /// during [`Driver::finish`].
    pub(super) fn cleanup_mcp_on_finish(&mut self) {
        self.mcp_lease = None;
        self.runs.remove_mcp_config(Some(self.sidecars.id()));
    }

    /// Complete session-id adoption (`--fork-session` / session rename): swap
    /// the id and claim, and schedule an MCP refresh when extra MCP tokens were
    /// minted under the pre-adoption id so the next idle retirement or turn
    /// respawn rebinds them to the adopted id.
    pub(super) fn finish_adopt_mcp(&mut self, id: &str, claim: Option<SessionClaim>) {
        self.id = id.to_string();
        self.lease.replace(claim);
        if !self.is_chat() && self.mcp_lease.is_some() {
            self.mcp_refresh = true;
        }
    }
}
