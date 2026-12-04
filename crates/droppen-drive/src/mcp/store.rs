//! Persistent store and validation for instance-scoped extra MCP servers.
//!
//! Rows live in `Paths::instance_db()` (`mcp_servers` table). Writes are
//! serialized through a process-wide mutex around the read-modify-write cycle
//! and committed atomically through `droppen_instance::db`.

use std::collections::HashSet;
use std::fmt;
use std::path::PathBuf;

use gotcha::axum::http::header::{HeaderName, HeaderValue};
use gotcha::Schematic;
use serde::{Deserialize, Serialize};

use droppen_base::env_block::{parse_env_block, EnvVar};
use droppen_base::process_env::{
    redact_values_and_secrets, AGENTS_CONFIG_ENV, AGENTS_TOKEN_ENV, AGENTS_URL_ENV, DESKTOP_APP_ENV,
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
const DENIED_HEADERS: &[&str] = &[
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
const DENIED_MCP_ENV_KEYS: &[&str] = &[
    DESKTOP_APP_ENV,
    SHELL_READ_ENV,
    NOTIFY_URL_ENV,
    NOTIFY_TOKEN_ENV,
    AGENTS_URL_ENV,
    AGENTS_TOKEN_ENV,
    AGENTS_CONFIG_ENV,
    droppen_base::program::RUN_AS_ENV,
];

/// Serialize read-modify-write updates to `mcp_servers` within this process.
static WRITES: std::sync::Mutex<()> = std::sync::Mutex::new(());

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
    /// Client-visible projection: only `headerNames` and `envNames`, never
    /// values, and `lastCheck` without its `error` detail.
    pub fn info(&self) -> McpServerInfo {
        let (url, command, args) = match self.transport {
            McpTransport::Http => (Some(self.url.clone()).into(), None.into(), None.into()),
            McpTransport::Stdio => (None.into(), Some(self.command.clone()).into(), Some(self.args.clone()).into()),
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
    /// stdio env values, and sufficiently long URL query parameter values).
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

    /// Whether `other` has the same runtime connection/execution configuration
    /// (so a check result for `self` still describes `other`).
    pub fn same_runtime_config(&self, other: &McpServer) -> bool {
        self.transport == other.transport
            && self.url == other.url
            && self.headers == other.headers
            && self.command == other.command
            && self.args == other.args
            && self.env == other.env
            && self.timeout_secs == other.timeout_secs
    }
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
    /// Endpoint URL for `http` servers.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub url: Optional<String>,
    /// Configured HTTP header names, in order. Values are never returned.
    pub header_names: Vec<String>,
    /// Executable path or command name for `stdio` servers.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub command: Optional<String>,
    /// Command-line arguments for `stdio` servers.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub args: Optional<Vec<String>>,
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

/// Request body of `PUT /api/mcp-servers/{id}`; every field follows patch
/// semantics (absent leaves the stored value untouched).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Schematic)]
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
    /// Endpoint URL for `http` servers; required when creating an `http` server, absent leaves it alone.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub url: Optional<String>,
    /// HTTP headers for `http` servers; replaces all stored headers, `[]` clears them, absent leaves them alone.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub headers: Optional<Vec<McpHeaderInput>>,
    /// Executable path or command name for `stdio` servers; required when creating a `stdio` server, absent leaves it alone.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub command: Optional<String>,
    /// Command-line arguments for `stdio` servers; replaces all args, `[]` clears them, absent leaves them alone.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub args: Optional<Vec<String>>,
    /// `KEY=VALUE`-per-line environment block for `stdio` servers; `""` clears them, absent leaves them alone.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub env: Optional<String>,
    /// Per-request timeout in seconds (`1..=300`); `null` resets to default (30s), absent leaves it alone.
    #[serde(default, deserialize_with = "double_option", skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<Option<u32>>,
}

/// Serialized row stored in `instance_db`'s `mcp_servers` table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    created_at: String,
    #[serde(default)]
    updated_at: String,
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
            created_at: self.created_at,
            updated_at: self.updated_at,
        })
    }

    fn same_runtime_config(&self, server: &McpServer) -> bool {
        self.transport == server.transport
            && self.url == server.url
            && self.headers == server.headers
            && self.command == server.command
            && self.args == server.args
            && self.env == server.env
            && self.timeout_secs == server.timeout_secs
    }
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

/// Return `scheme://host[:port]/path` for safe logging and auditing, stripping
/// any userinfo, query string, and fragment.
pub fn sanitize_url_for_log(raw: &str) -> String {
    let Ok(parsed) = reqwest::Url::parse(raw.trim()) else {
        return String::new();
    };
    let Some(host) = parsed.host_str() else {
        return String::new();
    };
    match parsed.port() {
        Some(port) => format!("{}://{}:{}{}", parsed.scheme(), host, port, parsed.path()),
        None => format!("{}://{}{}", parsed.scheme(), host, parsed.path()),
    }
}

/// Extract URL query parameter values of at least [`MIN_QUERY_SECRET_LEN`]
/// bytes so they are also scrubbed by exact-value redaction.
pub fn url_query_secrets(raw: &str) -> Vec<String> {
    let Ok(parsed) = reqwest::Url::parse(raw.trim()) else {
        return Vec::new();
    };
    parsed
        .query_pairs()
        .filter_map(|(_, value)| (value.len() >= MIN_QUERY_SECRET_LEN).then(|| value.into_owned()))
        .collect()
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
fn validate_command(raw: &str) -> Result<String, String> {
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
fn validate_args(args: &[String]) -> Result<Vec<String>, String> {
    if args.len() > MAX_ARGS || args.iter().any(|arg| arg.len() > MAX_ARG || arg.contains(['\n', '\r', '\0'])) {
        return Err(format!("MCP server arguments must be at most {MAX_ARGS} single-line words"));
    }
    Ok(args.to_vec())
}

/// Parse a `KEY=VALUE` environment block for a stdio MCP server; an empty or
/// comment-only block clears the variables.
fn parse_env(block: &str) -> Result<Vec<EnvVar>, String> {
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
fn validate_agents(agents: &[String]) -> Result<Vec<String>, String> {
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
    pub fn upsert(&self, id: &str, patch: &McpServerUpdate) -> Result<(McpServer, bool), String> {
        validate_server_id(id)?;
        let _writing = WRITES.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let db = droppen_instance::db::at(&self.0);
        let rows = db.list_mcp_server_rows();
        let existing = rows.get(id).and_then(|raw| serde_json::from_str::<Stored>(raw).ok());
        let created = existing.is_none();
        if created && rows.len() >= MAX_SERVERS {
            return Err(format!("at most {MAX_SERVERS} extra MCP servers can be configured per instance"));
        }

        let now = iso8601(std::time::SystemTime::now());
        let (mut next, prev_runtime) = match existing {
            Some(stored) => {
                let prev = (
                    stored.transport,
                    stored.url.clone(),
                    stored.headers.clone(),
                    stored.command.clone(),
                    stored.args.clone(),
                    stored.env.clone(),
                    stored.timeout_secs,
                );
                (stored, Some(prev))
            }
            None => {
                let Some(transport) = patch.transport.0 else {
                    return Err("transport (\"http\" or \"stdio\") is required when creating an MCP server".into());
                };
                (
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
                        created_at: now.clone(),
                        updated_at: now.clone(),
                    },
                    None,
                )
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
                    return Err("command, args, and env apply only to stdio MCP servers".into());
                }
            }
            McpTransport::Stdio => {
                if patch.url.0.is_some() || patch.headers.0.is_some() {
                    return Err("url and headers apply only to http MCP servers".into());
                }
            }
        }

        if let Some(name) = patch.name.as_deref() {
            let name = name.trim();
            if name.len() > MAX_NAME || name.chars().any(char::is_control) {
                return Err(format!("the MCP server name must be a single line of at most {MAX_NAME} bytes"));
            }
            next.name = name.to_string();
        }
        if let Some(enabled) = patch.enabled.0 {
            next.enabled = enabled;
        }
        if let Some(agents) = patch.agents.0.as_deref() {
            next.agents = validate_agents(agents)?;
        }
        if let Some(timeout) = patch.timeout_secs {
            if let Some(secs) = timeout {
                if !(MIN_TIMEOUT_SECS..=MAX_TIMEOUT_SECS).contains(&secs) {
                    return Err(format!("timeoutSecs must be between {MIN_TIMEOUT_SECS} and {MAX_TIMEOUT_SECS}"));
                }
            }
            next.timeout_secs = timeout;
        }

        match next.transport {
            McpTransport::Http => {
                if let Some(url) = patch.url.as_deref() {
                    next.url = validate_url(url)?;
                }
                if let Some(headers) = patch.headers.0.as_deref() {
                    next.headers = validate_headers(headers)?;
                }
                if next.url.trim().is_empty() {
                    return Err("an HTTP MCP server requires a URL".into());
                }
            }
            McpTransport::Stdio => {
                if let Some(command) = patch.command.as_deref() {
                    next.command = validate_command(command)?;
                }
                if let Some(args) = patch.args.0.as_deref() {
                    next.args = validate_args(args)?;
                }
                if let Some(block) = patch.env.as_deref() {
                    next.env = parse_env(block)?;
                }
                if next.command.trim().is_empty() {
                    return Err("a stdio MCP server requires an executable command".into());
                }
            }
        }

        if let Some(prev) = prev_runtime {
            let runtime_changed = (
                next.transport,
                &next.url,
                &next.headers,
                &next.command,
                &next.args,
                &next.env,
                next.timeout_secs,
            ) != (prev.0, &prev.1, &prev.2, &prev.3, &prev.4, &prev.5, prev.6);
            if runtime_changed {
                next.last_check = None;
            }
        }
        if next.created_at.is_empty() {
            next.created_at = now.clone();
        }
        next.updated_at = now;

        let encoded = serde_json::to_string(&next).map_err(|error| error.to_string())?;
        db.put_mcp_server_row(id, &encoded)
            .map_err(|error| format!("cannot save MCP server: {error}"))?;
        let saved = next
            .into_server(id)
            .ok_or_else(|| "MCP server configuration is incomplete".to_string())?;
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
        if !stored.same_runtime_config(server) {
            return false;
        }
        stored.last_check = Some(check.clone());
        match serde_json::to_string(&stored) {
            Ok(encoded) => db.put_mcp_server_row(&server.id, &encoded).is_ok(),
            Err(_) => false,
        }
    }

    /// Every secret value across all MCP servers configured in this instance.
    pub fn all_secrets(&self) -> Vec<String> {
        self.list().iter().flat_map(McpServer::secret_values).collect()
    }

    /// Redact all stored MCP server secrets and `sk-…` patterns from `text`.
    pub fn redact(&self, text: &str) -> String {
        let secrets = self.all_secrets();
        redact_values_and_secrets(text, secrets.iter().map(String::as_str))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store_at(dir: &std::path::Path, instance: &str) -> McpServerStore {
        let paths = Paths::for_instance(dir.to_path_buf(), instance);
        McpServerStore::of(&paths)
    }

    fn http_create(url: &str, headers: Vec<(&str, &str)>) -> McpServerUpdate {
        McpServerUpdate {
            transport: Some(McpTransport::Http).into(),
            url: Some(url.to_string()).into(),
            headers: Some(
                headers
                    .into_iter()
                    .map(|(name, value)| McpHeaderInput {
                        name: name.to_string(),
                        value: value.to_string(),
                    })
                    .collect(),
            )
            .into(),
            ..Default::default()
        }
    }

    fn stdio_create(command: &str, args: &[&str], env: Option<&str>) -> McpServerUpdate {
        McpServerUpdate {
            transport: Some(McpTransport::Stdio).into(),
            command: Some(command.to_string()).into(),
            args: Some(args.iter().map(|a| (*a).to_string()).collect()).into(),
            env: env.map(str::to_string).into(),
            ..Default::default()
        }
    }

    #[test]
    fn http_and_stdio_servers_round_trip_without_echoing_secrets() {
        let home = tempfile::tempdir().expect("tempdir");
        let store = store_at(home.path(), "default");

        let (http, created) = store
            .upsert(
                "example-memory",
                &McpServerUpdate {
                    name: Some("Example Memory".into()).into(),
                    agents: Some(vec!["agy".into(), "agy".into(), "opencode".into()]).into(),
                    timeout_secs: Some(Some(45)),
                    ..http_create(
                        "https://mcp.example.test/v1/mcp",
                        vec![
                            ("Authorization", "Bearer example-mcp-aaaaaaaa"),
                            ("X-Api-Key", "example-key-bbbbbbbb"),
                        ],
                    )
                },
            )
            .expect("create http");
        assert!(created);
        assert_eq!(http.name, "Example Memory");
        assert!(http.enabled);
        assert_eq!(http.agents, vec!["agy", "opencode"]);
        assert_eq!(http.timeout_secs, Some(45));

        let http_json = serde_json::to_string(&http.info()).expect("encode");
        assert!(http_json.contains("Authorization"), "{http_json}");
        assert!(http_json.contains("X-Api-Key"), "{http_json}");
        assert!(!http_json.contains("example-mcp-aaaaaaaa"), "secret leaked: {http_json}");
        assert!(!http_json.contains("example-key-bbbbbbbb"), "secret leaked: {http_json}");
        let dbg = format!("{http:?}");
        assert!(!dbg.contains("example-mcp-aaaaaaaa"), "Debug leaked secret: {dbg}");

        let (stdio, created) = store
            .upsert(
                "example-local",
                &stdio_create(
                    "/usr/local/bin/example-mcp",
                    &["--stdio"],
                    Some("MCP_API_KEY=example-env-cccccccc\nexport MODE=readonly"),
                ),
            )
            .expect("create stdio");
        assert!(created);
        assert_eq!(stdio.name, "example-local");
        let stdio_json = serde_json::to_string(&stdio.info()).expect("encode");
        assert!(stdio_json.contains("MCP_API_KEY"), "{stdio_json}");
        assert!(stdio_json.contains("MODE"), "{stdio_json}");
        assert!(!stdio_json.contains("example-env-cccccccc"), "secret leaked: {stdio_json}");
        assert!(!format!("{stdio:?}").contains("example-env-cccccccc"));

        // Exact-value redaction covers both full headers, bare bearer tokens,
        // and stdio env values.
        let sample = "failed Bearer example-mcp-aaaaaaaa / bare example-mcp-aaaaaaaa / env example-env-cccccccc";
        let redacted = store.redact(sample);
        assert!(!redacted.contains("example-mcp-aaaaaaaa"), "{redacted}");
        assert!(!redacted.contains("example-env-cccccccc"), "{redacted}");
        assert_eq!(redacted, "failed [redacted] / bare [redacted] / env [redacted]");
    }

    #[test]
    fn patch_semantics_preserve_omitted_fields_and_clear_explicit_empty_fields() {
        let home = tempfile::tempdir().expect("tempdir");
        let store = store_at(home.path(), "default");

        store
            .upsert(
                "example-http",
                &McpServerUpdate {
                    timeout_secs: Some(Some(60)),
                    ..http_create("https://mcp.example.test/mcp", vec![("Authorization", "Bearer keep-aaaaaaaa")])
                },
            )
            .expect("create");

        let before = store.get("example-http").expect("stored");
        let check = McpServerCheck::ended(McpServerCheckState::Failed, Some("redacted diag".into()));
        assert!(store.record_check(&before, &check));

        // Patching only enabled/name keeps headers, url, timeout, and lastCheck.
        let (patched, created) = store
            .upsert(
                "example-http",
                &McpServerUpdate {
                    name: Some("Renamed".into()).into(),
                    enabled: Some(false).into(),
                    ..Default::default()
                },
            )
            .expect("patch");
        assert!(!created);
        assert_eq!(patched.name, "Renamed");
        assert!(!patched.enabled);
        assert_eq!(patched.headers.len(), 1);
        assert_eq!(patched.headers[0].value, "Bearer keep-aaaaaaaa");
        assert_eq!(patched.timeout_secs, Some(60));
        assert!(patched.last_check.is_some(), "metadata-only patch keeps lastCheck");
        assert!(patched.info().last_check.0.expect("lastCheck").error.0.is_none(), "DTO strips error");

        // Clearing headers and timeout resets them and invalidates lastCheck.
        let (cleared, _) = store
            .upsert(
                "example-http",
                &McpServerUpdate {
                    headers: Some(vec![]).into(),
                    timeout_secs: Some(None),
                    ..Default::default()
                },
            )
            .expect("clear");
        assert!(cleared.headers.is_empty());
        assert_eq!(cleared.timeout_secs, None);
        assert!(cleared.last_check.is_none(), "runtime config change clears lastCheck");

        // Switching transport from http to stdio purges old http fields.
        let (switched, _) = store
            .upsert(
                "example-http",
                &stdio_create("example-bin", &["serve"], Some("TOKEN=example-env-dddddddd")),
            )
            .expect("switch");
        assert_eq!(switched.transport, McpTransport::Stdio);
        assert!(switched.url.is_empty());
        assert!(switched.headers.is_empty());
        assert_eq!(switched.env.len(), 1);

        // Clearing env with empty string clears all env vars.
        let (env_cleared, _) = store
            .upsert(
                "example-http",
                &McpServerUpdate {
                    env: Some("  \n# empty\n".into()).into(),
                    ..Default::default()
                },
            )
            .expect("clear env");
        assert!(env_cleared.env.is_empty());
    }

    #[test]
    fn instances_stay_completely_isolated() {
        let home = tempfile::tempdir().expect("tempdir");
        let default_store = store_at(home.path(), "default");
        let staging_store = store_at(home.path(), "staging");

        default_store
            .upsert("example-a", &http_create("https://a.example.test/mcp", vec![]))
            .expect("default");
        staging_store
            .upsert("example-b", &http_create("https://b.example.test/mcp", vec![]))
            .expect("staging");

        assert_eq!(
            default_store.list().into_iter().map(|s| s.id).collect::<Vec<_>>(),
            vec!["example-a".to_string()]
        );
        assert_eq!(
            staging_store.list().into_iter().map(|s| s.id).collect::<Vec<_>>(),
            vec!["example-b".to_string()]
        );
        assert!(default_store.get("example-b").is_none());
        assert!(staging_store.get("example-a").is_none());
    }

    #[test]
    fn invalid_inputs_and_reserved_names_are_rejected_without_quoting_secrets() {
        let home = tempfile::tempdir().expect("tempdir");
        let store = store_at(home.path(), "default");

        // Reserved id and invalid slugs.
        assert!(store.upsert(RESERVED_SERVER_ID, &http_create("https://a.example.test", vec![])).is_err());
        assert!(store.upsert("../escape", &http_create("https://a.example.test", vec![])).is_err());
        assert!(store.upsert("Upper", &http_create("https://a.example.test", vec![])).is_err());
        assert!(store.upsert("-leading", &http_create("https://a.example.test", vec![])).is_err());

        // URL rules: bad scheme, embedded userinfo, control chars.
        assert!(store.upsert("u1", &http_create("file:///etc/passwd", vec![])).is_err());
        assert!(store.upsert("u2", &http_create("https://user:pass@mcp.example.test/mcp", vec![])).is_err());
        assert!(store.upsert("u3", &http_create("https://mcp.example.test/a\nb", vec![])).is_err());

        // Header rules: CRLF, controlled header, duplicate case-insensitively.
        let secret = "example-hdr-eeeeeeee";
        let crlf_err = store
            .upsert("h1", &http_create("https://mcp.example.test/mcp", vec![("X-Custom", &format!("{secret}\r\nX-Evil: 1"))]))
            .expect_err("crlf rejected");
        assert!(!crlf_err.contains(secret), "error must not quote secret value: {crlf_err}");
        assert!(store.upsert("h2", &http_create("https://mcp.example.test/mcp", vec![("Host", "evil.test")])).is_err());
        assert!(store.upsert("h3", &http_create("https://mcp.example.test/mcp", vec![("Content-Type", "text/plain")])).is_err());
        assert!(
            store
                .upsert(
                    "h4",
                    &http_create("https://mcp.example.test/mcp", vec![("X-Key", "one"), ("x-key", "two")])
                )
                .is_err()
        );

        // Stdio rules: relative path, denied env keys, Droppen internal env keys.
        assert!(store.upsert("s1", &stdio_create("./relative-bin", &[], None)).is_err());
        assert!(store.upsert("s2", &stdio_create("example-bin", &[], Some("PATH=/tmp"))).is_err());
        assert!(store.upsert("s3", &stdio_create("example-bin", &[], Some("LD_PRELOAD=/tmp/x.so"))).is_err());
        assert!(store.upsert("s4", &stdio_create("example-bin", &[], Some("DROPPEN_AGENTS_TOKEN=rha1.x"))).is_err());

        // Cross-transport field mismatch.
        let mixed = McpServerUpdate {
            transport: Some(McpTransport::Http).into(),
            url: Some("https://mcp.example.test/mcp".into()).into(),
            command: Some("/bin/echo".into()).into(),
            ..Default::default()
        };
        assert!(store.upsert("m1", &mixed).is_err());

        // Timeout bounds.
        assert!(
            store
                .upsert(
                    "t1",
                    &McpServerUpdate {
                        timeout_secs: Some(Some(0)),
                        ..http_create("https://mcp.example.test/mcp", vec![])
                    }
                )
                .is_err()
        );
        assert!(
            store
                .upsert(
                    "t2",
                    &McpServerUpdate {
                        timeout_secs: Some(Some(301)),
                        ..http_create("https://mcp.example.test/mcp", vec![])
                    }
                )
                .is_err()
        );

        assert!(store.list().is_empty(), "rejected writes persist nothing");
    }

    #[test]
    fn sanitize_url_strips_query_and_extracts_long_query_secrets() {
        let url = "https://mcp.example.test:8443/v1/mcp?api_key=example-qry-ffffffff&v=2#frag";
        assert_eq!(sanitize_url_for_log(url), "https://mcp.example.test:8443/v1/mcp");
        assert_eq!(url_query_secrets(url), vec!["example-qry-ffffffff".to_string()]);
    }

    /// Only the database layer (`droppen-instance/src/db/{migrations,mcp}.rs`)
    /// touches the `mcp_servers` SQL table directly; everything above goes
    /// through [`McpServerStore`].
    #[test]
    fn only_db_layer_queries_mcp_servers_table_directly() {
        fn walk(dir: &std::path::Path, found: &mut Vec<PathBuf>) {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if path.file_name().is_some_and(|name| name != "target") {
                        walk(&path, found);
                    }
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    found.push(path);
                }
            }
        }
        let root = std::fs::canonicalize(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
            .expect("repository root");
        let mut files = Vec::new();
        walk(&root.join("crates"), &mut files);
        let sql_pattern = ["FROM mcp_servers", "INTO mcp_servers", "TABLE IF NOT EXISTS mcp_servers"];
        let offenders: Vec<String> = files
            .iter()
            .filter_map(|path| {
                let rel = path.strip_prefix(&root).ok()?.display().to_string();
                let text = std::fs::read_to_string(path).ok()?;
                let hits = sql_pattern.iter().any(|p| text.contains(p));
                if !hits {
                    return None;
                }
                let allowed = matches!(
                    rel.as_str(),
                    "crates/droppen-instance/src/db/migrations.rs"
                        | "crates/droppen-instance/src/db/mcp.rs"
                        | "crates/droppen-drive/src/mcp/store.rs"
                );
                (!allowed).then_some(rel)
            })
            .collect();
        assert!(offenders.is_empty(), "direct SQL on mcp_servers outside db layer: {offenders:?}");
    }
}
