//! Persistent store and validation for instance-scoped extra MCP servers.
//!
//! Rows live in `Paths::instance_db()` (`mcp_servers` table). Writes are
//! serialized through a process-wide mutex around the read-modify-write cycle
//! and committed atomically through `droppen_instance::db`.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::PathBuf;

use gotcha::axum::http::header::{HeaderName, HeaderValue};
use gotcha::Schematic;
use serde::{Deserialize, Serialize};

use droppen_base::env_block::{parse_env_block, EnvVar};
use droppen_base::process_env::{
    AGENTS_CONFIG_ENV, AGENTS_TOKEN_ENV, AGENTS_URL_ENV, DESKTOP_APP_ENV, MCP_TOKEN_ENV, MCP_URL_ENV,
    NOTIFY_TOKEN_ENV, NOTIFY_URL_ENV, SHELL_READ_ENV,
};
use droppen_base::time::iso8601;
use droppen_http::openapi_ext::{double_option, Optional};
use droppen_instance::paths::Paths;

/// Built-in MCP server name reserved for Droppen's local agent bus.
pub const RESERVED_SERVER_ID: &str = "droppen-agents";
/// Maximum length of an MCP server slug id.
pub const MAX_SERVER_ID: usize = 64;
/// Maximum number of extra MCP servers configured per instance.
pub const MAX_SERVERS: usize = 32;
/// Maximum byte length of a server display name.
pub const MAX_NAME: usize = 64;
/// Maximum byte length of an HTTP endpoint URL.
pub const MAX_URL: usize = 2048;
/// Maximum number of custom HTTP headers per server.
pub const MAX_HEADERS: usize = 32;
/// Maximum byte length of one HTTP header value.
pub const MAX_HEADER_VALUE: usize = 8 * 1024;
/// Maximum byte length of a stdio command executable.
pub const MAX_COMMAND: usize = 4096;
/// Maximum number of arguments for a stdio server.
pub const MAX_ARGS: usize = 64;
/// Maximum byte length of a single stdio argument.
pub const MAX_ARG: usize = 4096;
/// Maximum number of agent ids in a server's `agents` filter.
pub const MAX_AGENTS_FILTER: usize = 64;
/// Default per-request timeout in seconds when `timeout_secs` is unset.
pub const DEFAULT_TIMEOUT_SECS: u32 = 30;
/// Minimum allowed per-request timeout in seconds.
pub const MIN_TIMEOUT_SECS: u32 = 1;
/// Maximum allowed per-request timeout in seconds.
pub const MAX_TIMEOUT_SECS: u32 = 300;
/// Maximum byte length kept in `McpServerCheck::error`.
pub const MAX_CHECK_ERROR: usize = 4096;
/// Maximum number of tool names retained in `McpServerCheck::tool_names`.
pub const MAX_CHECK_TOOLS: usize = 50;
/// Maximum character count for short strings reported by an upstream server.
pub const MAX_CHECK_WORD: usize = 256;

/// Minimum length of a URL query parameter value included in exact-value redaction.
const MIN_QUERY_SECRET_LEN: usize = 8;

/// HTTP headers controlled by transport/protocol framing or Droppen's bridge,
/// refused in user-configured `headers` (matched case-insensitively).
pub(super) const DENIED_HEADERS: &[&str] = &[
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "upgrade",
    "proxy-connection",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "accept",
    "content-type",
    "mcp-session-id",
    "mcp-protocol-version",
    "x-rh-agent",
    "x-rh-agent-device",
    "x-rh-plugin",
];

/// Droppen server-only environment variable names refused in stdio MCP `env`.
pub(super) const DENIED_MCP_ENV_KEYS: &[&str] = &[
    DESKTOP_APP_ENV,
    SHELL_READ_ENV,
    NOTIFY_URL_ENV,
    NOTIFY_TOKEN_ENV,
    AGENTS_URL_ENV,
    AGENTS_TOKEN_ENV,
    AGENTS_CONFIG_ENV,
    MCP_URL_ENV,
    MCP_TOKEN_ENV,
    droppen_base::program::RUN_AS_ENV,
];

/// Serialize read-modify-write updates to `mcp_servers` within this process.
static WRITES: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Typed error returned by [`McpServerStore::upsert`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreError {
    /// Client supplied invalid input or exceeded instance limits (`400`).
    Invalid(String),
    /// Existing stored row cannot be parsed by this binary version and is
    /// refused rather than silently overwritten (`409`).
    Conflict(String),
    /// Database I/O or serialization failure (`500`).
    Internal(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(msg) | Self::Conflict(msg) | Self::Internal(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for StoreError {}

/// Transport used to reach an extra MCP server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "snake_case")]
pub enum McpTransport {
    /// Remote or local Streamable HTTP MCP endpoint.
    Http,
    /// Local executable speaking JSON-RPC MCP over stdio.
    Stdio,
}

impl McpTransport {
    /// Wire / audit name of this transport.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Stdio => "stdio",
        }
    }
}

/// One stored HTTP header pair for an `http` MCP server. Never serialized to a
/// client response.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpHeader {
    /// Header name, shown back to clients in `headerNames`.
    pub name: String,
    /// Header value, stored privately and never echoed.
    pub value: String,
}

impl fmt::Debug for HttpHeader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpHeader")
            .field("name", &self.name)
            .field("value", &"[redacted]")
            .finish()
    }
}

/// One HTTP header in a `PUT /api/mcp-servers/{id}` request body.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct McpHeaderInput {
    /// HTTP header name (for example `Authorization` or `X-Api-Key`).
    pub name: String,
    /// HTTP header value. Stored privately and never echoed back.
    pub value: String,
}

impl fmt::Debug for McpHeaderInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpHeaderInput")
            .field("name", &self.name)
            .field("value", &"[redacted]")
            .finish()
    }
}

/// How a connectivity check of an extra MCP server ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "snake_case")]
pub enum McpServerCheckState {
    /// Completed MCP `initialize` and `tools/list`.
    Ready,
    /// Upstream refused authentication or authorization (HTTP 401 or 403).
    AuthError,
    /// Network, DNS, TLS, timeout, or executable-not-found failure.
    Unreachable,
    /// Endpoint responded, but not with valid MCP Streamable HTTP / JSON-RPC.
    ProtocolError,
    /// Server started or answered with an error.
    Failed,
}

/// Outcome of `POST /api/mcp-servers/{id}/check`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct McpServerCheck {
    /// When the check finished, ISO-8601.
    pub checked_at: String,
    /// Outcome classification.
    pub state: McpServerCheckState,
    /// Negotiated MCP protocol version, when `initialize` succeeded.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub protocol_version: Optional<String>,
    /// Server name reported by `initialize.result.serverInfo.name`.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub server_name: Optional<String>,
    /// Server version reported by `initialize.result.serverInfo.version`.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub server_version: Optional<String>,
    /// Number of tools returned by `tools/list`.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub tool_count: Optional<u32>,
    /// First tool names returned by `tools/list` (bounded and redacted).
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub tool_names: Optional<Vec<String>>,
    /// Redacted diagnostic error when not ready. Omitted from `GET /api/mcp-servers`;
    /// returned only by `POST` and `GET /api/mcp-servers/{id}/check`.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub error: Optional<String>,
}

impl McpServerCheck {
    /// Build a failed/non-ready check result with an error clipped to
    /// [`MAX_CHECK_ERROR`] bytes. The caller is responsible for redacting
    /// `error` before calling this.
    pub fn ended(state: McpServerCheckState, error: Option<String>) -> Self {
        let error = error.map(clip_bytes);
        Self {
            checked_at: iso8601(std::time::SystemTime::now()),
            state,
            protocol_version: None.into(),
            server_name: None.into(),
            server_version: None.into(),
            tool_count: None.into(),
            tool_names: None.into(),
            error: error.into(),
        }
    }

    /// Copy without `error`, as `GET /api/mcp-servers` and `PUT` responses return it.
    pub fn without_error(self) -> Self {
        Self {
            error: None.into(),
            ..self
        }
    }
}

/// Clip a UTF-8 string to [`MAX_CHECK_ERROR`] bytes with an ellipsis if truncated.
fn clip_bytes(mut text: String) -> String {
    if text.len() > MAX_CHECK_ERROR {
        let mut end = MAX_CHECK_ERROR;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push('\u{2026}');
    }
    text
}

/// One configured extra MCP server, secrets included. Never serialized directly
/// to a client response; always project through [`McpServer::info`].
#[derive(Clone, PartialEq, Eq)]
pub struct McpServer {
    /// Unique slug within this instance.
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// Whether this server is enabled.
    pub enabled: bool,
    /// Transport protocol (`http` or `stdio`).
    pub transport: McpTransport,
    /// ACP agent id allowlist; empty means all ACP agents.
    pub agents: Vec<String>,
    /// Endpoint URL for `http` servers.
    pub url: String,
    /// Custom HTTP headers for `http` servers.
    pub headers: Vec<HttpHeader>,
    /// Executable path or command name for `stdio` servers.
    pub command: String,
    /// Command-line arguments for `stdio` servers.
    pub args: Vec<String>,
    /// Environment variables for `stdio` servers.
    pub env: Vec<EnvVar>,
    /// Optional per-request timeout in seconds (`1..=300`).
    pub timeout_secs: Option<u32>,
    /// Last connectivity check result for the current configuration.
    pub last_check: Option<McpServerCheck>,
    /// Random value fixed when the row is created; an `rhm1` token carries
    /// the one it was minted against, so a server deleted and created again
    /// under the same id refuses the tokens of the old one.
    pub generation: String,
    /// ISO-8601 creation timestamp.
    pub created_at: String,
    /// ISO-8601 last-update timestamp.
    pub updated_at: String,
}

impl fmt::Debug for McpServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let header_names: Vec<&str> = self.headers.iter().map(|h| h.name.as_str()).collect();
        let env_names: Vec<&str> = self.env.iter().map(|v| v.key.as_str()).collect();
        f.debug_struct("McpServer")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("enabled", &self.enabled)
            .field("transport", &self.transport)
            .field("agents", &self.agents)
            .field("url", &sanitize_url_for_log(&self.url))
            .field("header_names", &header_names)
            .field("command", &self.command)
            .field("args_count", &self.args.len())
            .field("env_names", &env_names)
            .field("timeout_secs", &self.timeout_secs)
            .finish_non_exhaustive()
    }
}

impl McpServer {
    /// Client-visible projection for primary credentials: echoes `headerNames`,
    /// `envNames`, query-masked `url`, and `args`/`argsCount`, never credential
    /// values or `lastCheck.error`.
    pub fn info(&self) -> McpServerInfo {
        self.project(true)
    }

    /// Client-visible projection for a device on the cloud bridge, where the
    /// list is a `Use` route: same as [`Self::info`], except `args` is omitted
    /// (only `argsCount` is returned) so CLI flags carrying keys stay local.
    /// The server cannot tell an admin device from another here, so every
    /// bridged device gets this projection.
    pub fn info_for_use(&self) -> McpServerInfo {
        self.project(false)
    }

    fn project(&self, include_args: bool) -> McpServerInfo {
        let (url, command, args, args_count) = match self.transport {
            McpTransport::Http => (
                Some(mask_url_query(&self.url)).into(),
                None.into(),
                None.into(),
                None.into(),
            ),
            McpTransport::Stdio => (
                None.into(),
                Some(self.command.clone()).into(),
                if include_args {
                    Some(self.args.clone()).into()
                } else {
                    None.into()
                },
                Some(u32::try_from(self.args.len()).unwrap_or(u32::MAX)).into(),
            ),
        };
        McpServerInfo {
            id: self.id.clone(),
            name: self.name.clone(),
            enabled: self.enabled,
            transport: self.transport,
            agents: self.agents.clone(),
            url,
            header_names: self.headers.iter().map(|h| h.name.clone()).collect(),
            command,
            args,
            args_count,
            env_names: self.env.iter().map(|v| v.key.clone()).collect(),
            timeout_secs: self.timeout_secs.into(),
            last_check: self.last_check.clone().map(McpServerCheck::without_error).into(),
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.clone(),
        }
    }

    /// Effective per-request timeout in seconds.
    pub fn effective_timeout_secs(&self) -> u32 {
        self.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS)
    }

    /// Exact credential values held by this server (HTTP header values,
    /// stdio env values, and both raw percent-encoded and decoded URL query
    /// parameter values of at least 8 bytes).
    pub fn secret_values(&self) -> Vec<String> {
        let mut secrets = Vec::new();
        for header in &self.headers {
            if !header.value.is_empty() {
                secrets.push(header.value.clone());
            }
        }
        for var in &self.env {
            if !var.value.is_empty() {
                secrets.push(var.value.clone());
            }
        }
        if self.transport == McpTransport::Http && !self.url.is_empty() {
            secrets.extend(url_query_secrets(&self.url));
        }
        secrets
    }

    /// Runtime connection/execution fingerprint for comparing whether a
    /// connectivity check still describes this configuration.
    pub(super) fn runtime_config(&self) -> RuntimeConfig<'_> {
        RuntimeConfig {
            transport: self.transport,
            url: &self.url,
            headers: &self.headers,
            command: &self.command,
            args: &self.args,
            env: &self.env,
            timeout_secs: self.timeout_secs,
        }
    }
}

/// Borrowed view of the fields that determine runtime connection/execution
/// behavior; used as the single source of truth for `lastCheck` invalidation
/// and concurrent `record_check` verification.
#[derive(PartialEq, Eq)]
pub(super) struct RuntimeConfig<'a> {
    transport: McpTransport,
    url: &'a str,
    headers: &'a [HttpHeader],
    command: &'a str,
    args: &'a [String],
    env: &'a [EnvVar],
    timeout_secs: Option<u32>,
}

/// Client-visible representation of one extra MCP server: only header and
/// environment variable names, never values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct McpServerInfo {
    /// Unique slug within this instance (also the MCP server name sent to ACP).
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// Whether this server is enabled for ACP sessions.
    pub enabled: bool,
    /// Transport protocol (`http` or `stdio`).
    pub transport: McpTransport,
    /// ACP agent ids this server applies to; empty means all ACP agents.
    pub agents: Vec<String>,
    /// Endpoint URL for `http` servers; any query parameter values are masked
    /// (`?key=[redacted]`) and never echoed back.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub url: Optional<String>,
    /// Configured HTTP header names, in order. Values are never returned.
    pub header_names: Vec<String>,
    /// Executable path or command name for `stdio` servers.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub command: Optional<String>,
    /// Command-line arguments for `stdio` servers; omitted for a device that
    /// reaches this over the cloud bridge, which sees `argsCount` only.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub args: Optional<Vec<String>>,
    /// Number of configured command-line arguments for `stdio` servers.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub args_count: Optional<u32>,
    /// Configured environment variable names, in order. Values are never returned.
    pub env_names: Vec<String>,
    /// Per-request timeout override in seconds (`1..=300`), if set.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub timeout_secs: Optional<u32>,
    /// Outcome of the last connectivity check, without its `error` detail.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub last_check: Optional<McpServerCheck>,
    /// ISO-8601 creation timestamp.
    pub created_at: String,
    /// ISO-8601 last-update timestamp.
    pub updated_at: String,
}

/// Response of `GET /api/mcp-servers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct McpServerList {
    /// Configured extra MCP servers for this instance, sorted by id.
    pub servers: Vec<McpServerInfo>,
}

/// Reject an explicit JSON `null` on a credential patch field so callers cannot
/// accidentally believe `null` clears a stored secret when it would have been
/// silently kept. Absent keys still hit `#[serde(default)]` -> `Optional(None)`.
pub(crate) fn deserialize_non_null_optional<'de, D, T>(deserializer: D) -> Result<Optional<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    match Option::<T>::deserialize(deserializer)? {
        Some(value) => Ok(Optional(Some(value))),
        None => Err(serde::de::Error::custom(
            "must not be null; omit the field to keep the stored value or pass an empty value to clear it",
        )),
    }
}

/// Request body of `PUT /api/mcp-servers/{id}`; every field follows patch
/// semantics (absent leaves the stored value untouched). Explicit `null` on
/// credential fields (`url`, `headers`, `env`) is rejected with `400`.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct McpServerUpdate {
    /// Display name; `""` resets to the id, absent leaves it alone.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub name: Optional<String>,
    /// Whether the server is enabled; defaults to `true` on create, absent leaves it alone.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub enabled: Optional<bool>,
    /// Transport (`http` or `stdio`); required when creating a new server, absent leaves it alone.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub transport: Optional<McpTransport>,
    /// Restrict to specific ACP agent ids; `[]` applies to all ACP agents, absent leaves it alone.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub agents: Optional<Vec<String>>,
    /// Endpoint URL for `http` servers; required when creating an `http` server, absent leaves it alone (`null` returns 400).
    /// A query value sent as the mask `[redacted]` keeps the value saved for that parameter; one with no saved value returns 400.
    #[serde(
        default,
        deserialize_with = "deserialize_non_null_optional",
        skip_serializing_if = "Optional::is_none"
    )]
    pub url: Optional<String>,
    /// HTTP headers for `http` servers; replaces all stored headers, `[]` clears them, absent leaves them alone (`null` returns 400).
    #[serde(
        default,
        deserialize_with = "deserialize_non_null_optional",
        skip_serializing_if = "Optional::is_none"
    )]
    pub headers: Optional<Vec<McpHeaderInput>>,
    /// Executable path or command name for `stdio` servers; required when creating a `stdio` server, absent leaves it alone.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub command: Optional<String>,
    /// Command-line arguments for `stdio` servers; replaces all args, `[]` clears them, absent leaves them alone.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub args: Optional<Vec<String>>,
    /// `KEY=VALUE`-per-line environment block for `stdio` servers; `""` clears them, absent leaves them alone (`null` returns 400).
    #[serde(
        default,
        deserialize_with = "deserialize_non_null_optional",
        skip_serializing_if = "Optional::is_none"
    )]
    pub env: Optional<String>,
    /// Per-request timeout in seconds (`1..=300`); `null` resets to default (30s), absent leaves it alone.
    #[serde(default, deserialize_with = "double_option", skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<Option<u32>>,
}

/// Written out so `url` query values, `headers` values and the `env` block are
/// never formatted into logs or panic messages.
impl fmt::Debug for McpServerUpdate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let masked_url = self.url.0.as_deref().map(mask_url_query);
        let header_names: Option<Vec<&str>> = self
            .headers
            .0
            .as_ref()
            .map(|hs| hs.iter().map(|h| h.name.as_str()).collect());
        let env_marker = self.env.0.as_ref().map(|_| "[redacted]");
        f.debug_struct("McpServerUpdate")
            .field("name", &self.name.0)
            .field("enabled", &self.enabled.0)
            .field("transport", &self.transport.0)
            .field("agents", &self.agents.0)
            .field("url", &masked_url)
            .field("header_names", &header_names)
            .field("command", &self.command.0)
            .field("args_count", &self.args.0.as_ref().map(Vec::len))
            .field("env", &env_marker)
            .field("timeout_secs", &self.timeout_secs)
            .finish()
    }
}

/// Serialized row stored in `instance_db`'s `mcp_servers` table.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stored {
    #[serde(default)]
    name: String,
    #[serde(default = "default_enabled")]
    enabled: bool,
    transport: McpTransport,
    #[serde(default)]
    agents: Vec<String>,
    #[serde(default)]
    url: String,
    #[serde(default)]
    headers: Vec<HttpHeader>,
    #[serde(default)]
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: Vec<EnvVar>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    timeout_secs: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_check: Option<McpServerCheck>,
    #[serde(default)]
    generation: String,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
}

impl fmt::Debug for Stored {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let header_names: Vec<&str> = self.headers.iter().map(|h| h.name.as_str()).collect();
        let env_names: Vec<&str> = self.env.iter().map(|v| v.key.as_str()).collect();
        f.debug_struct("Stored")
            .field("name", &self.name)
            .field("enabled", &self.enabled)
            .field("transport", &self.transport)
            .field("agents", &self.agents)
            .field("url", &sanitize_url_for_log(&self.url))
            .field("header_names", &header_names)
            .field("command", &self.command)
            .field("args_count", &self.args.len())
            .field("env_names", &env_names)
            .field("timeout_secs", &self.timeout_secs)
            .finish_non_exhaustive()
    }
}

fn default_enabled() -> bool {
    true
}

impl Stored {
    fn into_server(self, id: &str) -> Option<McpServer> {
        match self.transport {
            McpTransport::Http if self.url.trim().is_empty() => return None,
            McpTransport::Stdio if self.command.trim().is_empty() => return None,
            _ => {}
        }
        let name = match self.name.trim() {
            "" => id.to_string(),
            trimmed => trimmed.to_string(),
        };
        Some(McpServer {
            id: id.to_string(),
            name,
            enabled: self.enabled,
            transport: self.transport,
            agents: self.agents,
            url: self.url,
            headers: self.headers,
            command: self.command,
            args: self.args,
            env: self.env,
            timeout_secs: self.timeout_secs,
            last_check: self.last_check,
            generation: self.generation,
            created_at: self.created_at,
            updated_at: self.updated_at,
        })
    }

    fn runtime_config(&self) -> RuntimeConfig<'_> {
        RuntimeConfig {
            transport: self.transport,
            url: &self.url,
            headers: &self.headers,
            command: &self.command,
            args: &self.args,
            env: &self.env,
            timeout_secs: self.timeout_secs,
        }
    }
}

/// A fresh row generation ([`McpServer::generation`]).
fn new_generation() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// Whether `id` is a valid slug (`[a-z0-9][a-z0-9-]{0,63}`).
pub fn valid_slug(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_SERVER_ID
        && id.bytes().next().is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Validate an MCP server id (valid slug and not [`RESERVED_SERVER_ID`]).
pub fn validate_server_id(id: &str) -> Result<(), String> {
    if !valid_slug(id) {
        return Err(format!(
            "an MCP server id must be 1-{MAX_SERVER_ID} lowercase letters, digits and dashes, starting with a letter or digit"
        ));
    }
    if id == RESERVED_SERVER_ID {
        return Err(format!("\"{RESERVED_SERVER_ID}\" is reserved for Droppen's built-in agent bus"));
    }
    Ok(())
}

/// Validate an HTTP MCP endpoint URL (`http://` or `https://`, with host,
/// without embedded credentials or control characters).
///
/// Note: private/loopback hosts are permitted so self-hosted and local MCP
/// servers work (only primary credentials / `Posture` may configure or check
/// them). Plain `http://` to a non-loopback host transmits `Authorization`
/// headers in cleartext; a warning about that is planned for the settings UI.
pub fn validate_url(raw: &str) -> Result<String, String> {
    let url = raw.trim();
    if url.is_empty() {
        return Err("an HTTP MCP server requires a URL".into());
    }
    if url.len() > MAX_URL {
        return Err(format!("the MCP server URL must be at most {MAX_URL} bytes"));
    }
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("the MCP server URL must not contain whitespace or control characters".into());
    }
    let parsed = reqwest::Url::parse(url).map_err(|_| "the MCP server URL is not a valid http:// or https:// URL".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("the MCP server URL must use http:// or https://".into());
    }
    if parsed.host_str().is_none_or(str::is_empty) {
        return Err("the MCP server URL must include a host".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("put credentials in headers rather than embedding them in the URL".into());
    }
    Ok(url.to_string())
}

/// `scheme://host[:port]/path` of `parsed`, without userinfo, query or fragment.
fn url_base(parsed: &reqwest::Url) -> Option<String> {
    let host = parsed.host_str()?;
    Some(match parsed.port() {
        Some(port) => format!("{}://{}:{}{}", parsed.scheme(), host, port, parsed.path()),
        None => format!("{}://{}{}", parsed.scheme(), host, parsed.path()),
    })
}

/// Return `scheme://host[:port]/path` for safe logging and auditing, stripping
/// any userinfo, query string, and fragment.
pub fn sanitize_url_for_log(raw: &str) -> String {
    reqwest::Url::parse(raw.trim())
        .ok()
        .and_then(|parsed| url_base(&parsed))
        .unwrap_or_default()
}

/// Return `scheme://host[:port]/path` with query parameter names preserved and
/// every query value masked as `[redacted]` (bare query tokens without `=` are
/// masked completely; fragments and userinfo are stripped). Used for API
/// responses (`McpServer::info`) so URL query credentials are never echoed.
/// A credential in the URL *path* is not recognized; it belongs in a header.
pub fn mask_url_query(raw: &str) -> String {
    let Ok(parsed) = reqwest::Url::parse(raw.trim()) else {
        return String::new();
    };
    let Some(base) = url_base(&parsed) else {
        return String::new();
    };
    let Some(raw_query) = parsed.query() else {
        return base;
    };
    let masked: Vec<String> = raw_query
        .split('&')
        .filter(|seg| !seg.is_empty())
        .map(|seg| match seg.split_once('=') {
            Some((key, _)) if !key.is_empty() => format!("{key}={MASKED_QUERY_VALUE}"),
            _ => MASKED_QUERY_VALUE.to_string(),
        })
        .collect();
    if masked.is_empty() {
        base
    } else {
        format!("{base}?{}", masked.join("&"))
    }
}

/// What [`mask_url_query`] shows in place of a query value.
const MASKED_QUERY_VALUE: &str = "[redacted]";

fn is_masked_query_value(value: &str) -> bool {
    value == MASKED_QUERY_VALUE || value.eq_ignore_ascii_case("%5Bredacted%5D")
}

/// `raw` with each query value [`mask_url_query`] masked put back from
/// `stored`, so a client that saves the URL it was shown keeps the
/// credential rather than replacing it with the mask. A masked `name=` takes
/// the saved value of the same occurrence of `name` (counting every `name=`,
/// masked or not); a masked bare token, the saved bare token in the same
/// position among the bare ones. A mask with no saved value to stand for is
/// refused: the client cannot have seen one.
fn unmask_url_query(raw: &str, stored: &str) -> Result<String, String> {
    let raw = raw.trim();
    let (main, fragment) = match raw.split_once('#') {
        Some((main, fragment)) => (main, Some(fragment)),
        None => (raw, None),
    };
    let Some((before, query)) = main.split_once('?') else {
        return Ok(raw.to_string());
    };
    let masked_name = |segment: &str| match segment.split_once('=') {
        Some((name, value)) if !name.is_empty() && is_masked_query_value(value) => Some(name.to_string()),
        _ => None,
    };
    let masked_bare = |segment: &str| is_masked_query_value(segment);
    if !query.split('&').any(|segment| masked_name(segment).is_some() || masked_bare(segment)) {
        return Ok(raw.to_string());
    }

    // The saved values, split the way `mask_url_query` split them.
    let mut saved_named: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut saved_bare: Vec<&str> = Vec::new();
    let parsed = reqwest::Url::parse(stored.trim()).ok();
    let saved_query = parsed.as_ref().and_then(reqwest::Url::query).unwrap_or_default();
    for segment in saved_query.split('&').filter(|segment| !segment.is_empty()) {
        match segment.split_once('=') {
            Some((name, value)) if !name.is_empty() => saved_named.entry(name).or_default().push(value),
            _ => saved_bare.push(segment),
        }
    }
    let missing = || "the URL has a masked query value ([redacted]) with no saved value to keep; enter the value itself".to_string();
    // Occurrences are counted over every segment, masked or typed in, so the
    // second `name=` takes the second saved value whatever the first holds.
    let mut named_seen: HashMap<&str, usize> = HashMap::new();
    let mut bare_seen = 0;
    let mut segments = Vec::new();
    for segment in query.split('&') {
        if segment.is_empty() {
            segments.push(segment.to_string());
            continue;
        }
        match segment.split_once('=') {
            Some((name, _)) if !name.is_empty() => {
                let seen = named_seen.entry(name).or_default();
                let at = *seen;
                *seen += 1;
                if masked_name(segment).is_some() {
                    let value = saved_named.get(name).and_then(|values| values.get(at)).ok_or_else(missing)?;
                    segments.push(format!("{name}={value}"));
                    continue;
                }
            }
            _ => {
                let at = bare_seen;
                bare_seen += 1;
                if masked_bare(segment) {
                    segments.push(saved_bare.get(at).ok_or_else(missing)?.to_string());
                    continue;
                }
            }
        }
        segments.push(segment.to_string());
    }
    let mut url = format!("{before}?{}", segments.join("&"));
    if let Some(fragment) = fragment {
        url.push('#');
        url.push_str(fragment);
    }
    Ok(url)
}

/// Extract URL query parameter values of at least [`MIN_QUERY_SECRET_LEN`]
/// bytes in **both** their raw percent-encoded form and percent-decoded form so
/// exact-value redaction catches encoded URLs (e.g. in logs or error snippets)
/// as well as decoded echoes.
pub fn url_query_secrets(raw: &str) -> Vec<String> {
    let Ok(parsed) = reqwest::Url::parse(raw.trim()) else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    if let Some(raw_query) = parsed.query() {
        for seg in raw_query.split('&').filter(|s| !s.is_empty()) {
            let candidate = match seg.split_once('=') {
                Some((_, val)) => val,
                None => seg,
            };
            if candidate.len() >= MIN_QUERY_SECRET_LEN && seen.insert(candidate.to_string()) {
                out.push(candidate.to_string());
            }
        }
    }
    for (_, value) in parsed.query_pairs() {
        if value.len() >= MIN_QUERY_SECRET_LEN && seen.insert(value.as_ref().to_string()) {
            out.push(value.into_owned());
        }
    }
    out
}

/// Validate a list of HTTP header inputs without ever quoting rejected values.
pub fn validate_headers(inputs: &[McpHeaderInput]) -> Result<Vec<HttpHeader>, String> {
    if inputs.len() > MAX_HEADERS {
        return Err(format!("at most {MAX_HEADERS} HTTP headers can be configured per MCP server"));
    }
    let mut seen = HashSet::with_capacity(inputs.len());
    let mut out = Vec::with_capacity(inputs.len());
    for (index, input) in inputs.iter().enumerate() {
        let number = index + 1;
        let name = input.name.trim();
        if name.is_empty() || name.contains(['\r', '\n', '\0']) {
            return Err(format!("header #{number} must have a valid HTTP header name"));
        }
        let parsed_name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| format!("header #{number} is not a valid HTTP header name"))?;
        let lower = parsed_name.as_str().to_string();
        if DENIED_HEADERS.contains(&lower.as_str()) {
            return Err(format!("header \"{name}\" is managed by Droppen or HTTP framing and cannot be overridden"));
        }
        if !seen.insert(lower) {
            return Err(format!("header \"{name}\" is configured more than once"));
        }
        let value = input.value.trim();
        if value.len() > MAX_HEADER_VALUE {
            return Err(format!("header \"{name}\" value exceeds {MAX_HEADER_VALUE} bytes"));
        }
        if value.contains(['\r', '\n', '\0']) || HeaderValue::from_str(value).is_err() {
            return Err(format!("header \"{name}\" contains invalid characters"));
        }
        out.push(HttpHeader {
            name: name.to_string(),
            value: value.to_string(),
        });
    }
    Ok(out)
}

/// Validate a stdio executable command (absolute path or bare command name).
pub(super) fn validate_command(raw: &str) -> Result<String, String> {
    let command = raw.trim();
    if command.is_empty() {
        return Err("a stdio MCP server requires an executable command".into());
    }
    if command.len() > MAX_COMMAND || command.contains(['\n', '\r', '\0']) {
        return Err("the MCP server executable must be a single path or command name".into());
    }
    if command.contains('/') && !command.starts_with('/') {
        return Err("the MCP server executable must be an absolute path, or a command name to look up on PATH".into());
    }
    Ok(command.to_string())
}

/// Validate stdio command arguments.
pub(super) fn validate_args(args: &[String]) -> Result<Vec<String>, String> {
    if args.len() > MAX_ARGS || args.iter().any(|arg| arg.len() > MAX_ARG || arg.contains(['\n', '\r', '\0'])) {
        return Err(format!("MCP server arguments must be at most {MAX_ARGS} single-line words"));
    }
    Ok(args.to_vec())
}

/// Parse a `KEY=VALUE` environment block for a stdio MCP server; an empty or
/// comment-only block clears the variables.
pub(super) fn parse_env(block: &str) -> Result<Vec<EnvVar>, String> {
    let empty = block
        .trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .all(|line| line.is_empty() || line.starts_with('#'));
    if empty {
        return Ok(Vec::new());
    }
    let vars = parse_env_block(block).map_err(|error| error.to_string())?;
    for var in &vars {
        if DENIED_MCP_ENV_KEYS.contains(&var.key.as_str()) {
            return Err(format!("{} is reserved by Droppen and cannot be set on an MCP server", var.key));
        }
    }
    Ok(vars)
}

/// Validate and deduplicate an `agents` filter list.
pub(super) fn validate_agents(agents: &[String]) -> Result<Vec<String>, String> {
    if agents.len() > MAX_AGENTS_FILTER {
        return Err(format!("at most {MAX_AGENTS_FILTER} ACP agent ids can be listed"));
    }
    let mut seen = HashSet::with_capacity(agents.len());
    let mut out = Vec::with_capacity(agents.len());
    for raw in agents {
        let id = raw.trim();
        if !valid_slug(id) {
            return Err(format!(
                "every agent id must be 1-{MAX_SERVER_ID} lowercase letters, digits and dashes, starting with a letter or digit"
            ));
        }
        if seen.insert(id.to_string()) {
            out.push(id.to_string());
        }
    }
    Ok(out)
}

/// Instance-scoped store over `Paths::instance_db()`.
#[derive(Debug, Clone)]
pub struct McpServerStore(PathBuf);

impl McpServerStore {
    /// Store for the instance named by `paths`.
    pub fn of(paths: &Paths) -> Self {
        Self(paths.instance_db())
    }

    /// Every configured extra MCP server for this instance, sorted by id.
    pub fn list(&self) -> Vec<McpServer> {
        droppen_instance::db::at(&self.0)
            .list_mcp_server_rows()
            .into_iter()
            .filter(|(id, _)| validate_server_id(id).is_ok())
            .filter_map(|(id, raw)| serde_json::from_str::<Stored>(&raw).ok()?.into_server(&id))
            .collect()
    }

    /// One configured extra MCP server by `id`, or `None`.
    pub fn get(&self, id: &str) -> Option<McpServer> {
        if validate_server_id(id).is_err() {
            return None;
        }
        let raw = droppen_instance::db::at(&self.0).get_mcp_server_row(id)?;
        serde_json::from_str::<Stored>(&raw).ok()?.into_server(id)
    }

    /// Create or patch the MCP server `id`. Returns `(saved, created)`.
    ///
    /// Refuses with [`StoreError::Conflict`] (`409`) if an existing row for
    /// `id` cannot be parsed by this binary version (forward-compatibility
    /// protection against overwriting rows written by a newer release).
    pub fn upsert(&self, id: &str, patch: &McpServerUpdate) -> Result<(McpServer, bool), StoreError> {
        validate_server_id(id).map_err(StoreError::Invalid)?;
        let _writing = WRITES.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let db = droppen_instance::db::at(&self.0);
        let rows = db
            .try_list_mcp_server_rows()
            .map_err(|error| StoreError::Internal(format!("cannot read MCP servers: {error}")))?;
        let existing = match rows.get(id) {
            Some(raw) => match serde_json::from_str::<Stored>(raw) {
                Ok(stored) => Some(stored),
                Err(_) => {
                    tracing::warn!(server_id = %id, "mcp: refusing to overwrite unparseable mcp_servers row");
                    return Err(StoreError::Conflict(format!(
                        "stored MCP server \"{id}\" uses an unrecognized format; refusing to overwrite"
                    )));
                }
            },
            None => None,
        };
        let created = existing.is_none();
        if created && rows.len() >= MAX_SERVERS {
            return Err(StoreError::Invalid(format!(
                "at most {MAX_SERVERS} extra MCP servers can be configured per instance"
            )));
        }

        let now = iso8601(std::time::SystemTime::now());
        let prev_snapshot = existing.clone();
        let mut next = match existing {
            Some(stored) => stored,
            None => {
                let Some(transport) = patch.transport.0 else {
                    return Err(StoreError::Invalid(
                        "transport (\"http\" or \"stdio\") is required when creating an MCP server".into(),
                    ));
                };
                Stored {
                    name: String::new(),
                    enabled: true,
                    transport,
                    agents: Vec::new(),
                    url: String::new(),
                    headers: Vec::new(),
                    command: String::new(),
                    args: Vec::new(),
                    env: Vec::new(),
                    timeout_secs: None,
                    last_check: None,
                    generation: new_generation(),
                    created_at: now.clone(),
                    updated_at: now.clone(),
                }
            }
        };

        if let Some(new_transport) = patch.transport.0 {
            if new_transport != next.transport {
                next.transport = new_transport;
                // Purge fields belonging to the previous transport so stale
                // credentials never linger in SQLite.
                match new_transport {
                    McpTransport::Http => {
                        next.command.clear();
                        next.args.clear();
                        next.env.clear();
                    }
                    McpTransport::Stdio => {
                        next.url.clear();
                        next.headers.clear();
                    }
                }
            }
        }

        // Reject fields that belong to the other transport.
        match next.transport {
            McpTransport::Http => {
                if patch.command.0.is_some() || patch.args.0.is_some() || patch.env.0.is_some() {
                    return Err(StoreError::Invalid(
                        "command, args, and env apply only to stdio MCP servers".into(),
                    ));
                }
            }
            McpTransport::Stdio => {
                if patch.url.0.is_some() || patch.headers.0.is_some() {
                    return Err(StoreError::Invalid(
                        "url and headers apply only to http MCP servers".into(),
                    ));
                }
            }
        }

        if let Some(name) = patch.name.as_deref() {
            let name = name.trim();
            if name.len() > MAX_NAME || name.chars().any(char::is_control) {
                return Err(StoreError::Invalid(format!(
                    "the MCP server name must be a single line of at most {MAX_NAME} bytes"
                )));
            }
            next.name = name.to_string();
        }
        if let Some(enabled) = patch.enabled.0 {
            next.enabled = enabled;
        }
        if let Some(agents) = patch.agents.0.as_deref() {
            next.agents = validate_agents(agents).map_err(StoreError::Invalid)?;
        }
        if let Some(timeout) = patch.timeout_secs {
            if let Some(secs) = timeout {
                if !(MIN_TIMEOUT_SECS..=MAX_TIMEOUT_SECS).contains(&secs) {
                    return Err(StoreError::Invalid(format!(
                        "timeoutSecs must be between {MIN_TIMEOUT_SECS} and {MAX_TIMEOUT_SECS}"
                    )));
                }
            }
            next.timeout_secs = timeout;
        }

        match next.transport {
            McpTransport::Http => {
                if let Some(url) = patch.url.as_deref() {
                    let url = unmask_url_query(url, &next.url).map_err(StoreError::Invalid)?;
                    next.url = validate_url(&url).map_err(StoreError::Invalid)?;
                }
                if let Some(headers) = patch.headers.0.as_deref() {
                    next.headers = validate_headers(headers).map_err(StoreError::Invalid)?;
                }
                if next.url.trim().is_empty() {
                    return Err(StoreError::Invalid("an HTTP MCP server requires a URL".into()));
                }
            }
            McpTransport::Stdio => {
                if let Some(command) = patch.command.as_deref() {
                    next.command = validate_command(command).map_err(StoreError::Invalid)?;
                }
                if let Some(args) = patch.args.0.as_deref() {
                    next.args = validate_args(args).map_err(StoreError::Invalid)?;
                }
                if let Some(block) = patch.env.as_deref() {
                    next.env = parse_env(block).map_err(StoreError::Invalid)?;
                }
                if next.command.trim().is_empty() {
                    return Err(StoreError::Invalid(
                        "a stdio MCP server requires an executable command".into(),
                    ));
                }
            }
        }

        if let Some(prev) = prev_snapshot {
            if next.runtime_config() != prev.runtime_config() {
                next.last_check = None;
            }
        }
        if next.created_at.is_empty() {
            next.created_at = now.clone();
        }
        if next.generation.is_empty() {
            next.generation = new_generation();
        }
        next.updated_at = now;

        let encoded = serde_json::to_string(&next).map_err(|error| StoreError::Internal(error.to_string()))?;
        db.put_mcp_server_row(id, &encoded)
            .map_err(|error| StoreError::Internal(format!("cannot save MCP server: {error}")))?;
        let saved = next
            .into_server(id)
            .ok_or_else(|| StoreError::Invalid("MCP server configuration is incomplete".to_string()))?;
        Ok((saved, created))
    }

    /// Delete the MCP server `id` and return its previous configuration when it
    /// existed.
    pub fn remove(&self, id: &str) -> Result<Option<McpServer>, String> {
        if validate_server_id(id).is_err() {
            return Ok(None);
        }
        let _writing = WRITES.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let db = droppen_instance::db::at(&self.0);
        let existing = db
            .get_mcp_server_row(id)
            .and_then(|raw| serde_json::from_str::<Stored>(&raw).ok())
            .and_then(|stored| stored.into_server(id));
        if existing.is_none() {
            return Ok(None);
        }
        db.delete_mcp_server_row(id)
            .map_err(|error| format!("cannot remove MCP server: {error}"))?;
        Ok(existing)
    }

    /// Persist `check` as `server`'s `last_check` unless its runtime config
    /// changed while the check ran. Returns `true` when persisted.
    pub fn record_check(&self, server: &McpServer, check: &McpServerCheck) -> bool {
        let _writing = WRITES.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let db = droppen_instance::db::at(&self.0);
        let Some(mut stored) = db
            .get_mcp_server_row(&server.id)
            .and_then(|raw| serde_json::from_str::<Stored>(&raw).ok())
        else {
            return false;
        };
        if stored.runtime_config() != server.runtime_config() {
            return false;
        }
        stored.last_check = Some(check.clone());
        match serde_json::to_string(&stored) {
            Ok(encoded) => db.put_mcp_server_row(&server.id, &encoded).is_ok(),
            Err(_) => false,
        }
    }

    /// Every secret value across all MCP servers configured in this instance,
    /// together with whether every stored row parsed cleanly.
    ///
    /// A row this binary cannot parse (one a newer release wrote, say) still
    /// gives up what looks like a credential in it: header and env values and
    /// URL query values, read from the JSON as it is ([`loose_row_secrets`]).
    pub fn try_all_secrets(&self) -> Result<(Vec<String>, bool), String> {
        let rows = droppen_instance::db::at(&self.0)
            .try_list_mcp_server_rows()
            .map_err(|error| error.to_string())?;
        let mut all_parsed = true;
        let mut secrets = Vec::new();
        for (id, raw) in rows {
            let parsed = validate_server_id(&id)
                .ok()
                .and_then(|()| serde_json::from_str::<Stored>(&raw).ok())
                .and_then(|stored| stored.into_server(&id));
            match parsed {
                Some(server) => secrets.extend(server.secret_values()),
                None => {
                    all_parsed = false;
                    tracing::warn!("mcp: an mcp_servers row does not parse; redacting its credential-shaped values");
                    secrets.extend(loose_row_secrets(&raw));
                }
            }
        }
        Ok((secrets, all_parsed))
    }
}

/// Credential-shaped values of a stored row this binary cannot parse: every
/// `value` string under `headers` and `env`, and the query values of `url`.
fn loose_row_secrets(raw: &str) -> Vec<String> {
    let Ok(row) = serde_json::from_str::<serde_json::Value>(raw) else {
        return Vec::new();
    };
    let mut secrets: Vec<String> = ["headers", "env"]
        .iter()
        .filter_map(|field| row.get(field)?.as_array())
        .flatten()
        .filter_map(|pair| pair.get("value")?.as_str())
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .collect();
    if let Some(url) = row.get("url").and_then(serde_json::Value::as_str) {
        secrets.extend(url_query_secrets(url));
    }
    secrets
}

#[cfg(test)]
mod tests;
