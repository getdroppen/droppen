//! What a spawn gains just before the CLI starts ([`SpawnDecoration`]): the
//! notify channel, the host's stdio MCP servers and the instance's extra MCP
//! servers ([`ExtraMcp`]).

use std::path::PathBuf;

use futures_util::future::BoxFuture;

use droppen_base::process_env::Env;
use droppen_sessions::Source;

/// One stdio MCP server injected into a session when it opens or spawns.
#[derive(Clone, PartialEq, Eq)]
pub struct StdioMcpServer {
    /// Server name under which the agent exposes its tools.
    pub name: String,
    /// Executable path to launch.
    pub command: PathBuf,
    /// Command-line arguments passed to `command`.
    pub args: Vec<String>,
    /// Environment variables passed to the MCP server process.
    pub env: Vec<(String, String)>,
}

/// Its `env` holds capability tokens: their values are not shown.
impl std::fmt::Debug for StdioMcpServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let env: Vec<(&str, &str)> = self.env.iter().map(|(name, _)| (name.as_str(), "[redacted]")).collect();
        f.debug_struct("StdioMcpServer")
            .field("name", &self.name)
            .field("command", &self.command)
            .field("args", &self.args)
            .field("env", &env)
            .finish()
    }
}

/// What keeps the tokens one process was given for the extra MCP servers
/// good: held for as long as that process runs, and dropped with it, after
/// which they are refused, renewed or not.
pub trait McpLease: Send + Sync {
    /// Whether its tokens have expired by the wall clock (a bridge that slept
    /// through its renewal, or was refused one): the process is to be started
    /// anew, with new ones, before the session's next turn.
    fn expired(&self) -> bool;

    /// End this lease immediately and wait until any server-hosted stdio MCP
    /// processes started under it have stopped and released their capacity
    /// slots. Dropping the lease also starts stopping them immediately without
    /// waiting.
    fn retire(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

/// The instance's extra MCP servers, as one session is given them.
#[derive(Clone, Default)]
pub struct ExtraMcp {
    /// Each a stdio bridge to Droppen's loopback proxy, carrying a token for
    /// this session and never the server's credentials.
    pub servers: Vec<StdioMcpServer>,
    /// What keeps the tokens in `servers` good ([`McpLease`]), for the process
    /// that is given them to hold.
    pub lease: Option<std::sync::Arc<dyn McpLease>>,
}

impl std::fmt::Debug for ExtraMcp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtraMcp")
            .field("servers", &self.servers)
            .field("lease", &self.lease.is_some())
            .finish()
    }
}

/// What a spawn gains just before the CLI starts, beyond its root and its
/// account: the notify channel and any host-managed stdio MCP servers.
///
/// A port, because what goes in is the channel's business and the spawn only
/// knows when. Infallible: a session that cannot notify or attach a host MCP
/// server is still a session, and one refused for want of either would be worse.
pub trait SpawnDecoration: Send + Sync {
    /// Add to `env` what session `id` of `source` starts with.
    fn decorate<'a>(&'a self, source: Source, id: &'a str, env: &'a mut Env) -> BoxFuture<'a, ()>;

    /// Host-managed stdio MCP servers to attach to session `id` of `source`.
    fn mcp_servers<'a>(&'a self, _source: Source, _id: &'a str) -> BoxFuture<'a, Vec<StdioMcpServer>> {
        Box::pin(async { Vec::new() })
    }

    /// The instance's extra MCP servers that session `id` of `source`, running
    /// agent `agent` (`"claude"`, `"codex"`, `"agy"`, or an ACP agent id), is
    /// given besides the host's own ([`ExtraMcp`]): each a stdio bridge to
    /// Droppen's loopback proxy, carrying a token for this session and never
    /// the server's credentials.
    fn extra_mcp_servers<'a>(&'a self, _source: Source, _id: &'a str, _agent: &'a str) -> BoxFuture<'a, ExtraMcp> {
        Box::pin(async { ExtraMcp::default() })
    }

    /// What [`SpawnDecoration::extra_mcp_servers`] would start for `agent`'s
    /// sessions, as commands and arguments only: no token is issued for it.
    /// For telling those processes from others.
    fn extra_mcp_specs<'a>(&'a self, _agent: &'a str) -> BoxFuture<'a, Vec<StdioMcpServer>> {
        Box::pin(async { Vec::new() })
    }

    /// Re-register an in-memory [`McpLease`] after a server restart from
    /// validated `rhm1` tokens recovered from a live resident's private
    /// (`0600`) MCP config file for session `id` of `source` running `agent`.
    /// Returns `None` when none of `tokens` are valid, unrevoked, and scoped
    /// to `(source, id, agent)`.
    fn rehydrate_mcp_lease(
        &self,
        _source: Source,
        _id: &str,
        _agent: &str,
        _tokens: &[String],
    ) -> Option<std::sync::Arc<dyn McpLease>> {
        None
    }

    /// Host-managed stdio MCP server descriptors (command and arguments)
    /// without minting a session capability token yet, for providers such as
    /// Codex `thread/start` that must pass `-c mcp_servers.*` before the
    /// canonical session id is known.
    fn pending_mcp_servers<'a>(&'a self, source: Source) -> BoxFuture<'a, Vec<StdioMcpServer>> {
        Box::pin(async move {
            self.mcp_servers(source, "")
                .await
                .into_iter()
                .map(|mut server| {
                    server.env.clear();
                    server
                })
                .collect()
        })
    }
}
