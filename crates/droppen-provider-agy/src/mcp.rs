//! Instance extra MCP servers in Antigravity (`agy`) sessions: open-request
//! assembly, timeout-fallback session opening, deduplicated transcript notices,
//! and live session renewal.

use std::future::Future;
use std::path::Path;

use droppen_acp::conn;
use droppen_acp::launch::StartedAcp;
use droppen_acp::mcp::{open_with_extra, prepare_open_request, OpenRequest, OpenTarget};
use droppen_provider::InjectError;
use droppen_sessions::util::McpNotice;
use droppen_sessions::Source;

use crate::{AgyRuns, START_TIMEOUT};

/// Agent identifier used for extra-MCP scoping and structured logs.
pub(crate) const AGENT_ID: &str = "agy";

/// Human-readable agent name used in user-facing error messages.
pub(crate) const AGENT_NAME: &str = "Antigravity";

impl AgyRuns {
    /// Build the [`OpenRequest`] for session `id` in `workdir`, attaching both
    /// host-managed MCP servers (`droppen-agents`) and instance extra MCP
    /// servers scoped to `"agy"`.
    pub(crate) async fn open_request<'a>(&self, id: &str, workdir: &'a Path, reopen: Option<&'a str>) -> OpenRequest<'a> {
        prepare_open_request(
            self.decoration.as_ref(),
            id,
            OpenTarget {
                source: Source::Agy,
                agent_id: AGENT_ID,
                agent_name: AGENT_NAME,
                workdir,
                reopen,
            },
        )
        .await
    }

    /// Open the session described by `request` in `started`, falling back to a
    /// restarted process without extra MCP servers if opening with them times out.
    pub(crate) async fn open_in<F, Fut>(
        &self,
        started: StartedAcp,
        request: OpenRequest<'_>,
        restart: F,
    ) -> Result<(StartedAcp, conn::Opened), InjectError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<StartedAcp, InjectError>>,
    {
        open_with_extra(started, request, START_TIMEOUT, START_TIMEOUT, restart, |s| {
            self.host.redact(s)
        })
        .await
    }

    /// Compute deduplicated notices for extra MCP servers left out of session `id`.
    pub(crate) fn mcp_notices(&self, id: &str, dropped: &[String], unsupported: &[String]) -> Vec<McpNotice> {
        self.mcp_noticed.take_notices(id, dropped, unsupported)
    }

    /// Forget recorded extra-MCP notices for session `id` (called on archive).
    pub(crate) fn clear_mcp_notices(&self, id: &str) {
        self.mcp_noticed.clear(id);
    }

    /// Notify every live Antigravity driver that extra MCP servers changed.
    pub(crate) fn refresh_mcp(&self) {
        let handles: Vec<_> = self
            .handles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|handle| handle.is_alive())
            .cloned()
            .collect();
        for handle in handles {
            handle.refresh_mcp();
        }
    }
}
