//! Instance-scoped extra MCP servers for ACP sessions.
//!
//! Each Droppen instance stores its configured extra MCP servers in
//! `instance_db`'s `mcp_servers` table (`0600` SQLite WAL), completely isolated
//! from sibling instances and never written to TOML. Credentials (HTTP headers
//! and stdio environment variables) are write-only on the HTTP API: list and
//! mutation responses echo only `headerNames` and `envNames`, and every stored
//! secret value is fed into [`droppen_provider::RunHost::redact`] via the
//! [`droppen_provider::ExtraSecrets`] port so values are scrubbed before
//! reaching errors, stderr tails, transcripts, or check diagnostics.

pub mod check;
pub mod routes;
pub mod store;

use std::sync::Arc;

use droppen_instance::paths::Paths;
use droppen_provider::ExtraSecrets;

pub use routes::McpState;
pub use store::{
    HttpHeader, McpHeaderInput, McpServer, McpServerCheck, McpServerCheckState, McpServerInfo, McpServerList,
    McpServerStore, McpServerUpdate, McpTransport,
};

/// Service handle for this instance's extra MCP server configuration and
/// connectivity checks.
pub struct McpServers {
    paths: Arc<Paths>,
    http: reqwest::Client,
}

impl McpServers {
    /// Build the instance-scoped MCP server service for `paths`.
    pub fn new(paths: Arc<Paths>) -> Self {
        let http = reqwest::Client::builder()
            // Never follow redirects automatically: a 3xx redirect to another
            // host would risk forwarding configured Authorization headers.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("HTTP client for MCP checks");
        Self { paths, http }
    }

    /// Backing store over `paths.instance_db()`.
    pub fn store(&self) -> McpServerStore {
        McpServerStore::of(&self.paths)
    }

    /// Outbound HTTP client used by connectivity checks.
    pub(crate) fn http(&self) -> &reqwest::Client {
        &self.http
    }
}

impl ExtraSecrets for McpServers {
    fn secrets(&self) -> Vec<String> {
        self.store().all_secrets()
    }
}
