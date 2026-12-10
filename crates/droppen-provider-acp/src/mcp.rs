//! The instance's extra MCP servers in ACP sessions: which a session is
//! given, how its session is opened with them, what it is told of those it
//! runs without, and their renewal when they change.

use std::path::Path;
use std::time::Duration;

use droppen_acp::conn;
use droppen_acp::launch::StartedAcp;
use droppen_acp::mcp::{open_with_extra, prepare_open_request, OpenRequest, OpenTarget};
use droppen_provider::InjectError;
use droppen_sessions::util::McpNotice;
use droppen_sessions::Source;

use crate::agents::AcpAgent;
use crate::{AcpRuns, Handle, START_TIMEOUT};

impl AcpRuns {
    /// How long one try at opening a session with its extra MCP servers may
    /// take ([`conn::Conn::open`]).
    pub(crate) fn open_try(&self) -> Duration {
        #[cfg(test)]
        {
            let limit = *self.open_try_override.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(limit) = limit {
                return limit;
            }
        }
        START_TIMEOUT
    }

    /// What opening session `id` of `agent` takes: `reopen`, or a new one in
    /// `workdir`, with the host's MCP servers and the extra ones as they are
    /// now.
    pub(crate) async fn open_request<'a>(
        &self,
        id: &str,
        agent: &'a AcpAgent,
        workdir: &'a Path,
        reopen: Option<&'a str>,
    ) -> OpenRequest<'a> {
        prepare_open_request(
            self.decoration.as_ref(),
            id,
            OpenTarget {
                source: Source::Acp,
                agent_id: &agent.id,
                agent_name: &agent.name,
                workdir,
                reopen,
            },
        )
        .await
    }

    /// Open the session `request` names in `started`. A try with the extra
    /// MCP servers that ran out of time ends `started`, which may still be on
    /// it, and the session is opened without them in the process `restart`
    /// starts, the servers said to be left out.
    pub(crate) async fn open_in<F, Fut>(
        &self,
        agent: &AcpAgent,
        started: StartedAcp,
        request: OpenRequest<'_>,
        restart: F,
    ) -> Result<(StartedAcp, conn::Opened), InjectError>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<StartedAcp, InjectError>>,
    {
        open_with_extra(started, request, self.open_try(), START_TIMEOUT, restart, |s| {
            self.redact_acp(agent, s)
        })
        .await
    }

    /// What session `id` is to be told about the extra MCP servers it runs
    /// without because the agent refused them (`dropped`): said once for as
    /// long as they stay the same, so a session reopened as it was is not told
    /// again.
    pub(crate) fn mcp_notices(&self, id: &str, dropped: &[String]) -> Option<McpNotice> {
        self.mcp_noticed.take_notice(id, dropped)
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
