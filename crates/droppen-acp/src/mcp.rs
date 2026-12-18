//! Shared extra MCP server helpers for ACP-backed providers (`droppen-provider-acp`
//! and `droppen-provider-agy`): open-request assembly, timeout-fallback session
//! opening, and deduplicated transcript notice tracking.

use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use droppen_provider::{ExtraMcp, InjectError, SpawnDecoration, StdioMcpServer};
use droppen_sessions::util::{McpNotice, McpNoticeReason};
use droppen_sessions::Source;

use crate::conn;
use crate::launch::StartedAcp;

/// Total timeout budget for opening a session with extra MCP servers at the
/// providers' limits: `initialize` and the at most three tries after it
/// ([`conn::Conn::open`]), each given one try's time
/// ([`droppen_provider::AGENT_OPEN_TRIES`]).
pub const OPEN_TIMEOUT: Duration = Duration::from_secs(droppen_provider::AGENT_OPEN_TRIES as u64 * droppen_provider::AGENT_START_TIMEOUT.as_secs());

/// Compute the outer open timeout for a session given its `extra` MCP servers:
/// with them, [`droppen_provider::AGENT_OPEN_TRIES`] tries of `try_timeout`;
/// without, one `start_timeout`.
pub fn open_timeout<T>(extra: &[T], try_timeout: Duration, start_timeout: Duration) -> Duration {
    if extra.is_empty() {
        start_timeout
    } else {
        try_timeout * droppen_provider::AGENT_OPEN_TRIES
    }
}

/// Identity of an ACP session being opened, passed to [`prepare_open_request`].
pub struct OpenTarget<'a> {
    /// Provider source owning this session (`Source::Acp` or `Source::Agy`).
    pub source: Source,
    /// Agent identifier used for extra-MCP scoping and structured logs.
    pub agent_id: &'a str,
    /// Human-readable agent name used in user-facing error messages.
    pub agent_name: &'a str,
    /// Working directory passed to `session/new` or `session/load`.
    pub workdir: &'a Path,
    /// Existing native agent session id for `session/load`, or `None` for `session/new`.
    pub reopen: Option<&'a str>,
}

/// Prepared parameters for opening an ACP session via [`open_with_extra`]:
/// host-managed stdio MCP servers plus instance-configured extra MCP servers
/// and their token lease.
pub struct OpenRequest<'a> {
    /// Agent identifier used in structured logs.
    pub agent_id: &'a str,
    /// Human-readable agent name used in user-facing error messages.
    pub agent_name: &'a str,
    /// Working directory passed to `session/new` or `session/load`.
    pub workdir: &'a Path,
    /// Existing native agent session id for `session/load`, or `None` for `session/new`.
    pub reopen: Option<&'a str>,
    /// Host-managed stdio MCP servers (such as `droppen-agents`).
    pub mcp_servers: Vec<StdioMcpServer>,
    /// Instance-configured extra MCP servers and their token lease.
    pub extra: ExtraMcp,
}

/// Assemble an [`OpenRequest`] for `session_id` and `target` from `decoration`,
/// logging only session id, agent id, server count, and server names (never
/// URLs, headers, or tokens).
pub async fn prepare_open_request<'a>(
    decoration: &dyn SpawnDecoration,
    session_id: &str,
    target: OpenTarget<'a>,
) -> OpenRequest<'a> {
    let mcp_servers = decoration.mcp_servers(target.source, session_id).await;
    let extra = decoration
        .extra_mcp_servers(target.source, session_id, target.agent_id)
        .await;
    if !extra.servers.is_empty() {
        let names: Vec<&str> = extra.servers.iter().map(|server| server.name.as_str()).collect();
        tracing::info!(
            session = %session_id,
            agent = %target.agent_id,
            count = names.len(),
            servers = %names.join(","),
            "acp: attaching extra MCP servers"
        );
    }
    OpenRequest {
        agent_id: target.agent_id,
        agent_name: target.agent_name,
        workdir: target.workdir,
        reopen: target.reopen,
        mcp_servers,
        extra,
    }
}

/// Open the session described by `request` in `started`.
///
/// If a try with extra MCP servers times out ([`conn::timed_out`]), `started`
/// is terminated (because the agent may still be blocked on the timed-out
/// request) and `restart` launches a fresh child process that opens the session
/// without extra MCP servers, recording their names in [`conn::Opened::dropped`]
/// and dropping the unused token lease.
///
/// So the whole takes up to [`droppen_provider::agent_open_budget`] of
/// `try_timeout` and `start_timeout`, more than [`open_timeout`]: the second
/// process gets its whole start, besides the time between the two.
pub async fn open_with_extra<F, Fut>(
    mut started: StartedAcp,
    request: OpenRequest<'_>,
    try_timeout: Duration,
    start_timeout: Duration,
    restart: F,
    redact: impl Fn(&str) -> String,
) -> Result<(StartedAcp, conn::Opened), InjectError>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<StartedAcp, InjectError>>,
{
    let OpenRequest {
        agent_id,
        agent_name,
        workdir,
        reopen,
        mcp_servers,
        extra,
    } = request;
    let late = || {
        let doing = if reopen.is_some() { "reopen" } else { "open" };
        format!("{agent_name} did not {doing} the session in time")
    };
    let names: Vec<String> = extra.servers.iter().map(|server| server.name.clone()).collect();
    let opening = started
        .conn
        .open(reopen, workdir, mcp_servers.clone(), extra.servers, try_timeout);
    match tokio::time::timeout(open_timeout(&names, try_timeout, start_timeout), opening).await {
        Ok(Ok(mut opened)) => {
            opened.lease = extra.lease;
            Ok((started, opened))
        }
        Ok(Err(error)) if conn::timed_out(&error) => {
            tracing::warn!(
                agent = %agent_id,
                servers = %names.join(","),
                "acp: the agent took too long to open the session with its extra MCP servers; starting it again without them"
            );
            started.end().await;
            let mut started = restart().await?;
            match tokio::time::timeout(
                start_timeout,
                started.conn.open(reopen, workdir, mcp_servers, Vec::new(), start_timeout),
            )
            .await
            {
                Ok(Ok(mut opened)) => {
                    opened.dropped = names;
                    Ok((started, opened))
                }
                failed => {
                    let reason = match failed {
                        Ok(Err(error)) => error.to_string(),
                        _ => late(),
                    };
                    Err(started.fail(agent_name, reason, redact).await)
                }
            }
        }
        failed => {
            let reason = match failed {
                Ok(Err(error)) => error.to_string(),
                _ => late(),
            };
            Err(started.fail(agent_name, reason, redact).await)
        }
    }
}

/// Per-session deduplication tracker for extra-MCP refusal notices.
///
/// Each session is notified only when the set of refused servers changes, so
/// reopening a session with the same configuration does not repeat identical
/// notices. All lock acquisitions recover from poisoned mutexes.
#[derive(Default)]
pub struct McpNoticeTracker {
    noticed: Mutex<HashMap<String, Vec<String>>>,
}

impl McpNoticeTracker {
    /// Construct an empty notice tracker.
    pub fn new() -> Self {
        Self::default()
    }

    /// Compute the notice session `id` should record for `dropped`
    /// ([`McpNoticeReason::AgentRefused`]), returning `None` if the refused
    /// server list is unchanged since the last call for `id` or is empty.
    pub fn take_notice(&self, id: &str, dropped: &[String]) -> Option<McpNotice> {
        let mut noticed = self.noticed.lock().unwrap_or_else(|e| e.into_inner());
        let said = noticed.entry(id.to_string()).or_default();
        if said.as_slice() == dropped {
            return None;
        }
        *said = dropped.to_vec();
        (!dropped.is_empty()).then(|| McpNotice {
            reason: McpNoticeReason::AgentRefused,
            servers: dropped.to_vec(),
        })
    }

    /// Forget recorded notices for session `id` (for instance on archive).
    pub fn clear(&self, id: &str) {
        self.noticed.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
    }

    /// Whether any notice state is currently tracked for session `id`.
    pub fn contains_session(&self, id: &str) -> bool {
        self.noticed.lock().unwrap_or_else(|e| e.into_inner()).contains_key(id)
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use droppen_base::process_env::clean_env_bare;
    use droppen_instance::paths::Paths;

    use super::*;
    use crate::client::FsGuard;
    use crate::launch::{launch_acp, LaunchSpec};

    /// How long an opening takes at worst.
    mod budget;

    #[test]
    fn open_timeout_uses_start_timeout_when_empty_and_extended_budget_when_extra_present() {
        let start = Duration::from_secs(30);
        assert_eq!(open_timeout::<String>(&[], start, start), start);
        assert_eq!(open_timeout(&["memory"], start, start), 4 * start);
        let limit = droppen_provider::AGENT_START_TIMEOUT;
        assert_eq!(open_timeout(&["memory"], limit, limit), OPEN_TIMEOUT);
    }

    #[test]
    fn notice_tracker_deduplicates_emits_on_change_and_clears() {
        let tracker = McpNoticeTracker::new();
        let first = tracker.take_notice("s1", &["a".into()]);
        assert_eq!(
            first,
            Some(McpNotice {
                reason: McpNoticeReason::AgentRefused,
                servers: vec!["a".into()],
            })
        );
        assert!(tracker.contains_session("s1"));

        // Identical list produces no duplicate notice.
        assert!(tracker.take_notice("s1", &["a".into()]).is_none());

        // Clearing back to empty emits nothing, and re-appearing emits again.
        assert!(tracker.take_notice("s1", &[]).is_none());
        let again = tracker.take_notice("s1", &["a".into()]);
        assert_eq!(
            again,
            Some(McpNotice {
                reason: McpNoticeReason::AgentRefused,
                servers: vec!["a".into()],
            })
        );

        // Clearing session state forgets that session only.
        assert!(tracker.take_notice("s2", &["x".into()]).is_some());
        tracker.clear("s1");
        assert!(!tracker.contains_session("s1"));
        assert!(tracker.contains_session("s2"));
        assert!(tracker.take_notice("s1", &["a".into()]).is_some());
    }

    #[tokio::test]
    async fn open_with_extra_restarts_without_extra_on_timeout() {
        let dir = tempfile::tempdir().expect("tempdir");
        let script = dir.path().join("hang-mcp-agent");
        std::fs::write(
            &script,
            r#"#!/usr/bin/env python3
import json, sys, time
for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    method = msg.get("method")
    req_id = msg.get("id")
    if method == "initialize":
        sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": req_id, "result": {"protocolVersion": 1, "agentCapabilities": {"loadSession": True}}}) + "\n")
        sys.stdout.flush()
    elif method == "session/new":
        servers = msg.get("params", {}).get("mcpServers", [])
        if servers:
            time.sleep(10)
            continue
        sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "native-fallback"}}) + "\n")
        sys.stdout.flush()
"#,
        )
        .expect("write script");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");

        let paths = Paths::new(dir.path().to_path_buf());
        let workdir = dir.path().to_path_buf();
        let launches = Arc::new(AtomicUsize::new(0));
        let launch = {
            let script = script.clone();
            let workdir = workdir.clone();
            let launches = Arc::clone(&launches);
            move || {
                let script = script.clone();
                let workdir = workdir.clone();
                let paths = paths.clone();
                let launches = Arc::clone(&launches);
                async move {
                    launches.fetch_add(1, Ordering::SeqCst);
                    launch_acp(LaunchSpec {
                        label: "test-agent",
                        program: script.to_str().expect("utf8"),
                        args: &[],
                        workdir: &workdir,
                        base_env: clean_env_bare(),
                        fallback_env: None,
                        not_found_error: None,
                        install_hint: None,
                        guard: FsGuard::of(&paths),
                    })
                    .await
                }
            }
        };

        let started = launch().await.expect("initial launch");
        let request = OpenRequest {
            agent_id: "fake",
            agent_name: "Fake",
            workdir: &workdir,
            reopen: None,
            mcp_servers: Vec::new(),
            extra: ExtraMcp {
                servers: vec![StdioMcpServer {
                    name: "slow-mcp".into(),
                    command: PathBuf::from("/bin/true"),
                    args: Vec::new(),
                    env: Vec::new(),
                }],
                lease: None,
            },
        };

        let (started, opened) = open_with_extra(
            started,
            request,
            Duration::from_millis(250),
            Duration::from_secs(5),
            launch,
            str::to_owned,
        )
        .await
        .expect("fallback open succeeds");

        assert_eq!(launches.load(Ordering::SeqCst), 2, "restarted once after timeout");
        assert_eq!(opened.id, "native-fallback");
        assert_eq!(opened.dropped, vec!["slow-mcp".to_string()]);
        assert!(opened.lease.is_none());
        started.end().await;
    }
}
