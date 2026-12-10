//! The instance's extra MCP servers in ACP sessions: which a session is
//! given, how its session is opened with them, what it is told of those it
//! runs without, and their renewal when they change.

use std::path::Path;
use std::time::Duration;

use droppen_acp::conn;
use droppen_acp::launch::StartedAcp;
use droppen_provider::InjectError;
use droppen_sessions::util::{McpNotice, McpNoticeReason};
use droppen_sessions::Source;

use crate::agents::AcpAgent;
use crate::{AcpRuns, Handle, START_TIMEOUT};

/// How long opening a session with extra MCP servers may take in all: each of
/// its at most three tries has [`START_TIMEOUT`] ([`conn::Conn::open`]).
const OPEN_TIMEOUT: Duration = Duration::from_secs(4 * 120);

/// How long opening a session given the `extra` MCP servers may take.
fn open_timeout<T>(extra: &[T]) -> Duration {
    if extra.is_empty() {
        START_TIMEOUT
    } else {
        OPEN_TIMEOUT
    }
}

/// A session to open ([`AcpRuns::open_in`]): the agent's session `reopen`,
/// or a new one in `workdir`, with the host's `mcp_servers` and the `extra`
/// ones. Made by [`AcpRuns::open_request`].
pub(crate) struct OpenRequest<'a> {
    agent: &'a AcpAgent,
    workdir: &'a Path,
    reopen: Option<&'a str>,
    mcp_servers: Vec<droppen_provider::StdioMcpServer>,
    extra: droppen_provider::ExtraMcp,
}

impl AcpRuns {
    /// How long one try at opening a session with its extra MCP servers may
    /// take ([`conn::Conn::open`]).
    pub(crate) fn open_try(&self) -> Duration {
        #[cfg(test)]
        {
            let limit = *self.open_try_override.lock().unwrap();
            if let Some(limit) = limit {
                return limit;
            }
        }
        START_TIMEOUT
    }

    /// What opening session `id` of `agent` takes: `reopen`, or a new one in
    /// `workdir`, with the host's MCP servers and the extra ones as they are
    /// now.
    pub(crate) async fn open_request<'a>(&self, id: &str, agent: &'a AcpAgent, workdir: &'a Path, reopen: Option<&'a str>) -> OpenRequest<'a> {
        let mcp_servers = self.decoration.mcp_servers(Source::Acp, id).await;
        let extra = self.extra_mcp_servers(id, agent).await;
        OpenRequest { agent, workdir, reopen, mcp_servers, extra }
    }

    /// Open the session `request` names in `started`. A try with the extra
    /// MCP servers that ran out of time ends `started`, which may still be on
    /// it, and the session is opened without them in the process `restart`
    /// starts, the servers said to be left out.
    pub(crate) async fn open_in<F, Fut>(
        &self,
        mut started: StartedAcp,
        request: OpenRequest<'_>,
        restart: F,
    ) -> Result<(StartedAcp, conn::Opened), InjectError>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<StartedAcp, InjectError>>,
    {
        let OpenRequest { agent, workdir, reopen, mcp_servers, extra } = request;
        let late = || {
            let doing = if reopen.is_some() { "reopen" } else { "open" };
            format!("{} did not {doing} the session in time", agent.name)
        };
        let names: Vec<String> = extra.servers.iter().map(|server| server.name.clone()).collect();
        let opening = started.conn.open(reopen, workdir, mcp_servers.clone(), extra.servers, self.open_try());
        match tokio::time::timeout(open_timeout(&names), opening).await {
            Ok(Ok(mut opened)) => {
                opened.unsupported = extra.unsupported;
                opened.lease = extra.lease;
                Ok((started, opened))
            }
            Ok(Err(error)) if conn::timed_out(&error) => {
                tracing::warn!(agent = %agent.id, servers = %names.join(","), "acp: the agent took too long to open the session with its extra MCP servers; starting it again without them");
                started.end().await;
                let mut started = restart().await?;
                match tokio::time::timeout(START_TIMEOUT, started.conn.open(reopen, workdir, mcp_servers, Vec::new(), START_TIMEOUT)).await {
                    Ok(Ok(mut opened)) => {
                        opened.dropped = names;
                        opened.unsupported = extra.unsupported;
                        Ok((started, opened))
                    }
                    failed => {
                        let reason = match failed {
                            Ok(Err(error)) => error.to_string(),
                            _ => late(),
                        };
                        Err(started.fail(&agent.name, reason, |s| self.redact_acp(agent, s)).await)
                    }
                }
            }
            failed => {
                let reason = match failed {
                    Ok(Err(error)) => error.to_string(),
                    _ => late(),
                };
                Err(started.fail(&agent.name, reason, |s| self.redact_acp(agent, s)).await)
            }
        }
    }

    /// The instance's extra MCP servers session `id` of `agent` is given, as
    /// bridges ([`droppen_provider::SpawnDecoration::extra_mcp_servers`]). How
    /// many and which goes to the log; nothing of what they reach does.
    async fn extra_mcp_servers(&self, id: &str, agent: &AcpAgent) -> droppen_provider::ExtraMcp {
        let extra = self.decoration.extra_mcp_servers(Source::Acp, id, &agent.id).await;
        if !extra.servers.is_empty() {
            let names: Vec<&str> = extra.servers.iter().map(|server| server.name.as_str()).collect();
            tracing::info!(session = %id, agent = %agent.id, count = names.len(), servers = %names.join(","), "acp: attaching extra MCP servers");
        }
        extra
    }

    /// What session `id` is to be told about the extra MCP servers it runs
    /// without: the agent refused `dropped`, and `unsupported` run a local
    /// command, which sessions are not given yet. Each reason is said once
    /// for as long as its servers stay the same, so a session reopened as it
    /// was is not told again; the `stdio` ones also go to the log, by name.
    pub(crate) fn mcp_notices(&self, id: &str, dropped: &[String], unsupported: &[String]) -> Vec<McpNotice> {
        let mut noticed = self.mcp_noticed.lock().unwrap_or_else(|e| e.into_inner());
        let mut notices = Vec::new();
        for (reason, servers) in [(McpNoticeReason::AgentRefused, dropped), (McpNoticeReason::StdioUnsupported, unsupported)] {
            let said = noticed.entry((id.to_string(), reason)).or_default();
            if said.as_slice() == servers {
                continue;
            }
            *said = servers.to_vec();
            if servers.is_empty() {
                continue;
            }
            if reason == McpNoticeReason::StdioUnsupported {
                tracing::info!(session = %id, servers = %servers.join(","), reason = "stdio extra MCP servers are not given to sessions yet", "acp: extra MCP servers left out");
            }
            notices.push(McpNotice { reason, servers: servers.to_vec() });
        }
        notices
    }

    /// Give the sessions `which` picks their extra MCP servers anew
    /// ([`Handle::refresh_mcp`]): one with nothing to do, and no terminal
    /// running, ends now; any other is started anew before its next turn.
    /// Under the spawn gate, so a process starting meanwhile is among them.
    pub(crate) fn refresh_mcp_of(&self, which: impl Fn(&Handle) -> bool) {
        for handle in self.acp_servers.lock().unwrap_or_else(|e| e.into_inner()).values() {
            if which(handle) && handle.alive() {
                handle.refresh_mcp();
            }
        }
    }
}
