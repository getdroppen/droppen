//! Active read-only connectivity checks for configured extra MCP servers
//! (`POST /api/mcp-servers/{id}/check`).
//!
//! Performs an MCP JSON-RPC 2.0 `initialize` handshake followed by
//! `notifications/initialized` and `tools/list`, supporting both Streamable
//! HTTP (`application/json` and `text/event-stream`) and local `stdio` MCP
//! servers. Every upstream string and stderr snippet passes through the
//! caller-provided exact-value + pattern redactor before being returned or
//! stored.

use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use gotcha::axum::http::header::{HeaderName, HeaderValue};
use serde::Serialize;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

use droppen_base::process_env::{apply_env, clean_env, resolve_on_path};
use droppen_base::text::clip;
use droppen_base::time::iso8601;

use super::redact::redact_bounded;
use super::store::{
    sanitize_url_for_log, McpServer, McpServerCheck, McpServerCheckState, McpTransport, MAX_CHECK_TOOLS,
    MAX_CHECK_WORD, MAX_HEADER_VALUE,
};

/// MCP protocol version advertised during connectivity checks.
const MCP_PROTOCOL_VERSION: &str = "2025-03-26";
/// Upper bound on check timeout so a slow server cannot stall the check route
/// indefinitely.
const MAX_CHECK_TIMEOUT_SECS: u32 = 30;
/// Maximum HTTP response or SSE payload buffered during one check call (1 MiB).
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
/// Maximum response snippet included in HTTP error diagnostics.
const MAX_ERROR_SNIPPET_BYTES: usize = 512;
/// Read headroom for HTTP error snippets so secrets up to [`MAX_HEADER_VALUE`]
/// spanning byte 512 are redacted whole before whitespace collapsing and clipping.
const MAX_ERROR_SNIPPET_READ_BYTES: usize = MAX_ERROR_SNIPPET_BYTES + MAX_HEADER_VALUE;
/// Best-effort timeout for closing an HTTP MCP session (`DELETE`).
const DELETE_SESSION_TIMEOUT: Duration = Duration::from_secs(2);

/// Run a read-only connectivity check (`initialize` + `tools/list`) against
/// `server`, redacting all server-supplied strings and diagnostics through
/// `redact`. A `stdio` server runs in `home`, this server's home directory,
/// where a session's hosted one runs too.
///
/// Note on HTTP networking (design trade-off): checks intentionally allow
/// loopback and private network targets so self-hosted MCP servers work; only
/// primary credentials / `Posture` may invoke this endpoint. Plain `http://`
/// endpoints on non-loopback hosts transmit configured `Authorization` headers
/// in cleartext.
pub async fn check_server(
    http: &reqwest::Client,
    server: &McpServer,
    home: &std::path::Path,
    redact: impl Fn(&str) -> String + Send + Sync + 'static,
) -> McpServerCheck {
    let timeout = Duration::from_secs(u64::from(server.effective_timeout_secs().min(MAX_CHECK_TIMEOUT_SECS)));
    let redact: Arc<dyn Fn(&str) -> String + Send + Sync> = Arc::new(redact);
    match server.transport {
        McpTransport::Http => check_http(http, server, timeout, redact.as_ref()).await,
        McpTransport::Stdio => check_stdio(server, home, timeout, redact).await,
    }
}

/// An outbound MCP JSON-RPC 2.0 message: a request when `id` is set, a
/// notification when not.
#[derive(Serialize)]
pub(super) struct JsonRpc {
    jsonrpc: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<u64>,
    method: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    params: Option<JsonRpcParams>,
}

impl JsonRpc {
    fn request(id: u64, method: &'static str, params: JsonRpcParams) -> Self {
        Self {
            jsonrpc: "2.0",
            id: Some(id),
            method,
            params: Some(params),
        }
    }

    fn notification(method: &'static str) -> Self {
        Self {
            jsonrpc: "2.0",
            id: None,
            method,
            params: None,
        }
    }
}

#[derive(Serialize)]
#[serde(untagged)]
enum JsonRpcParams {
    Initialize(InitializeParams),
    Empty(EmptyObject),
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InitializeParams {
    protocol_version: &'static str,
    capabilities: EmptyObject,
    client_info: ClientInfo,
}

#[derive(Serialize)]
struct ClientInfo {
    name: &'static str,
    version: &'static str,
}

/// An empty JSON object, written `{}` (a unit struct would serialize as `null`).
#[derive(Serialize)]
struct EmptyObject {}

/// Build the MCP `initialize` JSON-RPC 2.0 request.
fn initialize_request() -> JsonRpc {
    JsonRpc::request(
        1,
        "initialize",
        JsonRpcParams::Initialize(InitializeParams {
            protocol_version: MCP_PROTOCOL_VERSION,
            capabilities: EmptyObject {},
            client_info: ClientInfo {
                name: "droppen",
                version: droppen_http::SERVER_VERSION,
            },
        }),
    )
}

/// Build the MCP `notifications/initialized` notification.
pub(super) fn initialized_notification() -> JsonRpc {
    JsonRpc::notification("notifications/initialized")
}

/// Build the MCP `tools/list` JSON-RPC 2.0 request.
fn tools_list_request() -> JsonRpc {
    JsonRpc::request(2, "tools/list", JsonRpcParams::Empty(EmptyObject {}))
}

/// Extracted server metadata from a successful `initialize` response.
struct InitSummary {
    protocol_version: Option<String>,
    server_name: Option<String>,
    server_version: Option<String>,
}

/// Parse `initialize` response, distinguishing JSON-RPC errors from valid
/// results and redacting + clipping all upstream fields.
fn parse_initialize_response(
    response: &Value,
    redact: &(dyn Fn(&str) -> String + Send + Sync),
) -> Result<InitSummary, McpServerCheck> {
    if let Some(error) = response.get("error") {
        let detail = format_jsonrpc_error(error);
        return Err(McpServerCheck::ended(
            McpServerCheckState::Failed,
            Some(redact(&format!("MCP initialize error: {detail}"))),
        ));
    }
    let Some(result) = response.get("result").and_then(Value::as_object) else {
        return Err(McpServerCheck::ended(
            McpServerCheckState::ProtocolError,
            Some("MCP initialize response did not contain a result object".into()),
        ));
    };
    let word = |raw: &str| clip(&redact(raw), MAX_CHECK_WORD);
    let protocol_version = result
        .get("protocolVersion")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(word);
    let server_info = result.get("serverInfo").and_then(Value::as_object);
    let server_name = server_info
        .and_then(|info| info.get("name"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(word);
    let server_version = server_info
        .and_then(|info| info.get("version"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(word);
    Ok(InitSummary {
        protocol_version,
        server_name,
        server_version,
    })
}

/// Parse `tools/list` response, returning `(tool_count, tool_names)`.
fn parse_tools_response(
    response: &Value,
    redact: &(dyn Fn(&str) -> String + Send + Sync),
) -> Result<(u32, Vec<String>), McpServerCheck> {
    if let Some(error) = response.get("error") {
        // Method not found (-32601) means the server exposes no tools capability;
        // initialize still succeeded.
        if error.get("code").and_then(Value::as_i64) == Some(-32601) {
            return Ok((0, Vec::new()));
        }
        let detail = format_jsonrpc_error(error);
        return Err(McpServerCheck::ended(
            McpServerCheckState::Failed,
            Some(redact(&format!("MCP tools/list error: {detail}"))),
        ));
    }
    let Some(tools) = response
        .get("result")
        .and_then(|r| r.get("tools"))
        .and_then(Value::as_array)
    else {
        return Err(McpServerCheck::ended(
            McpServerCheckState::ProtocolError,
            Some("MCP tools/list response did not contain a tools array".into()),
        ));
    };
    let count = u32::try_from(tools.len()).unwrap_or(u32::MAX);
    let names = tools
        .iter()
        .take(MAX_CHECK_TOOLS)
        .filter_map(|tool| tool.get("name").and_then(Value::as_str))
        .map(|name| clip(&redact(name), MAX_CHECK_WORD))
        .collect();
    Ok((count, names))
}

fn format_jsonrpc_error(error: &Value) -> String {
    let code = error.get("code").and_then(Value::as_i64);
    let msg = error.get("message").and_then(Value::as_str).unwrap_or("unknown error");
    match code {
        Some(code) => format!("{msg} (code {code})"),
        None => msg.to_string(),
    }
}

fn ready_check(init: InitSummary, tool_count: u32, tool_names: Vec<String>) -> McpServerCheck {
    McpServerCheck {
        checked_at: iso8601(std::time::SystemTime::now()),
        state: McpServerCheckState::Ready,
        protocol_version: init.protocol_version.into(),
        server_name: init.server_name.into(),
        server_version: init.server_version.into(),
        tool_count: Some(tool_count).into(),
        tool_names: Some(tool_names).into(),
        error: None.into(),
    }
}

// ----------------------------------------------------------------------- HTTP

async fn check_http(
    http: &reqwest::Client,
    server: &McpServer,
    timeout: Duration,
    redact: &(dyn Fn(&str) -> String + Send + Sync),
) -> McpServerCheck {
    let mut session = HttpSession {
        http,
        server,
        deadline: tokio::time::Instant::now() + timeout,
        redact,
        session_id: None,
        protocol_version: None,
    };
    let init_call = match session.call(&initialize_request(), 1).await {
        Ok(call) => call,
        Err(check) => return check,
    };
    session.session_id = init_call.session_id;

    let init = match parse_initialize_response(&init_call.body, redact) {
        Ok(summary) => summary,
        Err(check) => {
            session.close().await;
            return check;
        }
    };
    session.protocol_version = init.protocol_version.clone();

    // Best-effort `notifications/initialized` per MCP Streamable HTTP spec.
    let _ = session.notify(&initialized_notification()).await;

    let tools_call = match session.call(&tools_list_request(), 2).await {
        Ok(call) => call,
        Err(check) => {
            session.close().await;
            return check;
        }
    };

    session.close().await;

    match parse_tools_response(&tools_call.body, redact) {
        Ok((count, names)) => ready_check(init, count, names),
        Err(check) => check,
    }
}

struct HttpJsonRpcAnswer {
    body: Value,
    session_id: Option<String>,
}

/// Active Streamable HTTP session for a single [`check_http`] run.
///
/// Carries the shared check context together with the session identifier and
/// negotiated protocol version learned from `initialize`.
struct HttpSession<'a> {
    /// Caller-provided HTTP client for this server's endpoint (proxy and
    /// redirect policy already configured).
    http: &'a reqwest::Client,
    /// Configured MCP server being checked (endpoint URL and custom headers).
    server: &'a McpServer,
    /// Overall deadline for the check; each POST request and its response read
    /// use the time remaining until this instant, while [`Self::close`] uses
    /// [`DELETE_SESSION_TIMEOUT`] instead.
    deadline: tokio::time::Instant,
    /// Caller-supplied redactor applied to upstream text (transport errors,
    /// HTTP error snippets, and unexpected `Content-Type` values) before it is
    /// returned.
    redact: &'a (dyn Fn(&str) -> String + Send + Sync),
    /// Server-assigned `mcp-session-id` response header from the `initialize`
    /// HTTP call; `None` until that call returns a non-empty header. Sent on
    /// post-init POSTs and on [`Self::close`]; any `mcp-session-id` returned by
    /// `tools/list` is ignored.
    session_id: Option<String>,
    /// Negotiated `protocolVersion` parsed from the `initialize` JSON-RPC
    /// result (not an HTTP response header); `None` until
    /// [`parse_initialize_response`] extracts a non-empty value. Sent on
    /// post-init POSTs and omitted by [`Self::close`].
    protocol_version: Option<String>,
}

impl HttpSession<'_> {
    /// Attach the JSON-RPC content/accept headers, active session headers, and
    /// configured server headers (skipping any invalid header name or value) in
    /// that order.
    fn attach_headers(&self, mut req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        req = req
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream");
        if let Some(sid) = self.session_id.as_deref() {
            req = req.header("mcp-session-id", sid);
        }
        if let Some(ver) = self.protocol_version.as_deref() {
            req = req.header("mcp-protocol-version", ver);
        }
        for header in &self.server.headers {
            if let (Ok(name), Ok(value)) = (
                HeaderName::from_bytes(header.name.as_bytes()),
                HeaderValue::from_str(&header.value),
            ) {
                req = req.header(name, value);
            }
        }
        req
    }

    /// Send a best-effort JSON-RPC notification over HTTP POST using the time
    /// remaining until `self.deadline`.
    async fn notify(&self, payload: &JsonRpc) -> Result<(), ()> {
        let remaining = self.deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(());
        }
        let req = self
            .attach_headers(self.http.post(&self.server.url))
            .timeout(remaining)
            .json(payload);
        req.send().await.map(|_| ()).map_err(|_| ())
    }

    /// Best-effort `DELETE` to close the session assigned by `initialize`, if
    /// any. Sends `mcp-session-id` without `mcp-protocol-version` and uses
    /// [`DELETE_SESSION_TIMEOUT`] rather than `self.deadline`.
    async fn close(mut self) {
        if self.session_id.is_none() {
            return;
        }
        // Session teardown sends `mcp-session-id` without `mcp-protocol-version`.
        self.protocol_version = None;
        let req = self
            .attach_headers(self.http.delete(&self.server.url))
            .timeout(DELETE_SESSION_TIMEOUT);
        let _ = req.send().await;
    }

    /// Send a JSON-RPC request over HTTP POST and read the JSON or SSE response
    /// matching `expected_id`, redacting upstream diagnostics via `self.redact`.
    async fn call(&self, payload: &JsonRpc, expected_id: i64) -> Result<HttpJsonRpcAnswer, McpServerCheck> {
        let remaining = self.deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(McpServerCheck::ended(
                McpServerCheckState::Unreachable,
                Some("MCP server check timed out".into()),
            ));
        }

        let req = self
            .attach_headers(self.http.post(&self.server.url))
            .timeout(remaining)
            .json(payload);

        let response = req.send().await.map_err(|error| {
            let safe_url = sanitize_url_for_log(&self.server.url);
            let safe_err = error.without_url();
            let message = (self.redact)(&format!("cannot reach MCP server ({safe_url}): {safe_err}"));
            McpServerCheck::ended(McpServerCheckState::Unreachable, Some(message))
        })?;

        let status = response.status();
        let returned_session_id = response
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();

        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            let snippet = read_error_snippet(response, self.deadline, self.redact).await;
            let detail = if snippet.is_empty() {
                format!("authentication failed (HTTP {})", status.as_u16())
            } else {
                format!("authentication failed (HTTP {}): {snippet}", status.as_u16())
            };
            return Err(McpServerCheck::ended(McpServerCheckState::AuthError, Some(detail)));
        }

        if status.is_redirection() {
            return Err(McpServerCheck::ended(
                McpServerCheckState::ProtocolError,
                Some(format!(
                    "MCP endpoint returned HTTP {} redirect; configure the final endpoint URL directly",
                    status.as_u16()
                )),
            ));
        }

        if !status.is_success() {
            let snippet = read_error_snippet(response, self.deadline, self.redact).await;
            let detail = if snippet.is_empty() {
                format!("MCP endpoint returned HTTP {}", status.as_u16())
            } else {
                format!("MCP endpoint returned HTTP {}: {snippet}", status.as_u16())
            };
            return Err(McpServerCheck::ended(McpServerCheckState::Failed, Some(detail)));
        }

        let body = if crate::mcp_io::is_event_stream(&content_type) {
            read_sse_jsonrpc(response, expected_id, self.deadline).await?
        } else if content_type.starts_with("application/json") {
            let (bytes, truncated) = read_bounded_bytes(response, MAX_RESPONSE_BYTES, self.deadline).await?;
            if truncated {
                return Err(McpServerCheck::ended(
                    McpServerCheckState::ProtocolError,
                    Some("MCP endpoint response exceeded 1 MiB limit".into()),
                ));
            }
            let parsed: Value = serde_json::from_slice(&bytes).map_err(|_| {
                McpServerCheck::ended(
                    McpServerCheckState::ProtocolError,
                    Some("MCP endpoint returned invalid JSON".into()),
                )
            })?;
            extract_jsonrpc_by_id(parsed, expected_id).ok_or_else(|| {
                McpServerCheck::ended(
                    McpServerCheckState::ProtocolError,
                    Some("MCP JSON response did not include the expected JSON-RPC id".into()),
                )
            })?
        } else {
            return Err(McpServerCheck::ended(
                McpServerCheckState::ProtocolError,
                Some((self.redact)(&format!(
                    "unexpected Content-Type from MCP endpoint (expected application/json or text/event-stream, got {:?})",
                    content_type
                ))),
            ));
        };

        Ok(HttpJsonRpcAnswer {
            body,
            session_id: returned_session_id,
        })
    }
}

async fn read_error_snippet(
    response: reqwest::Response,
    deadline: tokio::time::Instant,
    redact: &(dyn Fn(&str) -> String + Send + Sync),
) -> String {
    let Ok((bytes, truncated)) = read_bounded_bytes(response, MAX_ERROR_SNIPPET_READ_BYTES, deadline).await else {
        return String::new();
    };
    // Redacted before whitespace is collapsed and the snippet clipped.
    let redacted = redact_bounded(&bytes, truncated, redact);
    let collapsed: String = redacted.split_whitespace().collect::<Vec<_>>().join(" ");
    clip(&collapsed, MAX_ERROR_SNIPPET_BYTES)
}

/// Read up to `limit` bytes from `response`, returning `(bytes, truncated)`
/// where `truncated` is `true` if the upstream sent at least `limit + 1` bytes.
async fn read_bounded_bytes(
    response: reqwest::Response,
    limit: usize,
    deadline: tokio::time::Instant,
) -> Result<(Vec<u8>, bool), McpServerCheck> {
    use crate::mcp_io::{BodyLimit, BoundedBodyError};
    crate::mcp_io::read_bounded_body(response, deadline, limit, BodyLimit::Truncate)
        .await
        .map_err(|err| match err {
            BoundedBodyError::Timeout { .. } => McpServerCheck::ended(
                McpServerCheckState::Unreachable,
                Some("MCP server response timed out".into()),
            ),
            BoundedBodyError::Transport { .. } | BoundedBodyError::TooLarge => McpServerCheck::ended(
                McpServerCheckState::Unreachable,
                Some("connection interrupted while reading MCP server response".into()),
            ),
        })
}

/// Incrementally read a `text/event-stream` response until a JSON-RPC message
/// matching `expected_id` arrives, stopping immediately so open SSE streams do
/// not hang the check.
async fn read_sse_jsonrpc(
    mut response: reqwest::Response,
    expected_id: i64,
    deadline: tokio::time::Instant,
) -> Result<Value, McpServerCheck> {
    let mut raw = Vec::new();
    let mut cursor = 0usize;
    let mut data_lines: Vec<String> = Vec::new();

    loop {
        while let Some(pos) = raw[cursor..].iter().position(|&b| b == b'\n') {
            let line_end = cursor + pos;
            let mut slice = &raw[cursor..line_end];
            if slice.ends_with(b"\r") {
                slice = &slice[..slice.len() - 1];
            }
            let line = String::from_utf8_lossy(slice);
            if line.is_empty() {
                if !data_lines.is_empty() {
                    let payload = data_lines.join("\n");
                    data_lines.clear();
                    if let Ok(value) = serde_json::from_str::<Value>(&payload) {
                        if let Some(matched) = extract_jsonrpc_by_id(value, expected_id) {
                            return Ok(matched);
                        }
                    }
                }
            } else if let Some(rest) = line.strip_prefix("data:") {
                let rest = rest.strip_prefix(' ').unwrap_or(rest);
                data_lines.push(rest.to_string());
            }
            cursor = line_end + 1;
        }

        if raw.len() >= MAX_RESPONSE_BYTES {
            break;
        }

        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(McpServerCheck::ended(
                McpServerCheckState::Unreachable,
                Some("MCP server SSE stream timed out".into()),
            ));
        }
        let next = tokio::time::timeout(remaining, response.chunk()).await.map_err(|_| {
            McpServerCheck::ended(
                McpServerCheckState::Unreachable,
                Some("MCP server SSE stream timed out".into()),
            )
        })?;
        match next {
            Ok(Some(chunk)) => {
                let space = MAX_RESPONSE_BYTES.saturating_sub(raw.len());
                raw.extend_from_slice(&chunk[..chunk.len().min(space)]);
            }
            Ok(None) => break,
            Err(_) => {
                return Err(McpServerCheck::ended(
                    McpServerCheckState::Unreachable,
                    Some("connection interrupted while reading MCP SSE stream".into()),
                ));
            }
        }
    }

    // Handle a trailing SSE event without a terminating blank line.
    if cursor < raw.len() {
        let mut slice = &raw[cursor..];
        if slice.ends_with(b"\r") {
            slice = &slice[..slice.len() - 1];
        }
        let line = String::from_utf8_lossy(slice);
        if let Some(rest) = line.strip_prefix("data:") {
            data_lines.push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
        }
    }
    if !data_lines.is_empty() {
        let payload = data_lines.join("\n");
        if let Ok(value) = serde_json::from_str::<Value>(&payload) {
            if let Some(matched) = extract_jsonrpc_by_id(value, expected_id) {
                return Ok(matched);
            }
        }
    }

    Err(McpServerCheck::ended(
        McpServerCheckState::ProtocolError,
        Some("MCP SSE response ended without a matching JSON-RPC result".into()),
    ))
}

fn extract_jsonrpc_by_id(value: Value, expected_id: i64) -> Option<Value> {
    match value {
        Value::Object(ref map) => (map.get("id").and_then(Value::as_i64) == Some(expected_id)).then_some(value),
        Value::Array(items) => items
            .into_iter()
            .find(|item| item.get("id").and_then(Value::as_i64) == Some(expected_id)),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
