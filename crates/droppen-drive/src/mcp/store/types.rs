//! The MCP server types: the server, its check, what a client sends and what it is shown.

use std::fmt;

use gotcha::Schematic;
use serde::{Deserialize, Serialize};

use droppen_base::env_block::EnvVar;
use droppen_base::time::iso8601;
use droppen_http::openapi_ext::{double_option, Optional};

use crate::credential_settings::deserialize_non_null_optional;

use super::url::{mask_url_query, sanitize_url_for_log, url_query_secrets};
use super::{DEFAULT_TIMEOUT_SECS, MAX_CHECK_ERROR};

#[cfg(doc)]
use super::McpServerStore;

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
        Self { error: None.into(), ..self }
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
    /// Agent id allowlist (`claude`, `codex`, `agy`, or custom ACP agent ids); empty means all non-chat sessions.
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
            McpTransport::Http => (Some(mask_url_query(&self.url)).into(), None.into(), None.into(), None.into()),
            McpTransport::Stdio => (
                None.into(),
                Some(self.command.clone()).into(),
                if include_args { Some(self.args.clone()).into() } else { None.into() },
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
    pub(in crate::mcp) fn runtime_config(&self) -> RuntimeConfig<'_> {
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
pub(in crate::mcp) struct RuntimeConfig<'a> {
    pub(super) transport: McpTransport,
    pub(super) url: &'a str,
    pub(super) headers: &'a [HttpHeader],
    pub(super) command: &'a str,
    pub(super) args: &'a [String],
    pub(super) env: &'a [EnvVar],
    pub(super) timeout_secs: Option<u32>,
}

/// Client-visible representation of one extra MCP server: only header and
/// environment variable names, never values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct McpServerInfo {
    /// Unique slug within this instance (also the default MCP server name).
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// Whether this server is enabled for non-chat agent sessions.
    pub enabled: bool,
    /// Transport protocol (`http` or `stdio`).
    pub transport: McpTransport,
    /// Agent ids (`claude`, `codex`, `agy`, or custom ACP agent ids) this server applies to; empty means all non-chat sessions.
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
    /// Restrict to specific agent ids (`claude`, `codex`, `agy`, or custom ACP agent ids); `[]` applies to all non-chat sessions, absent leaves it alone.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub agents: Optional<Vec<String>>,
    /// Endpoint URL for `http` servers; required when creating an `http` server, absent leaves it alone (`null` returns 400).
    /// A query value sent as the mask `[redacted]` keeps the value saved for that parameter; one with no saved value returns 400.
    #[serde(default, deserialize_with = "deserialize_non_null_optional", skip_serializing_if = "Optional::is_none")]
    pub url: Optional<String>,
    /// HTTP headers for `http` servers; replaces all stored headers, `[]` clears them, absent leaves them alone (`null` returns 400).
    #[serde(default, deserialize_with = "deserialize_non_null_optional", skip_serializing_if = "Optional::is_none")]
    pub headers: Optional<Vec<McpHeaderInput>>,
    /// Executable path or command name for `stdio` servers; required when creating a `stdio` server, absent leaves it alone.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub command: Optional<String>,
    /// Command-line arguments for `stdio` servers; replaces all args, `[]` clears them, absent leaves them alone.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub args: Optional<Vec<String>>,
    /// `KEY=VALUE`-per-line environment block for `stdio` servers; `""` clears them, absent leaves them alone (`null` returns 400).
    #[serde(default, deserialize_with = "deserialize_non_null_optional", skip_serializing_if = "Optional::is_none")]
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
        let header_names: Option<Vec<&str>> = self.headers.0.as_ref().map(|hs| hs.iter().map(|h| h.name.as_str()).collect());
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
