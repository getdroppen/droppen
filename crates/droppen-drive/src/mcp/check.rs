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
/// Maximum stderr bytes retained from a stdio server check.
const MAX_STDERR_BYTES: usize = 8 * 1024;
/// Longest stderr line kept raw while it is still arriving (see [`StderrTail`]).
const STDERR_REDACT_WINDOW: usize = MAX_STDERR_BYTES + MAX_HEADER_VALUE;
/// How long a stdio server's process group gets between `SIGTERM` and `SIGKILL`.
const STDIO_STOP_GRACE: Duration = Duration::from_millis(200);
/// Maximum JSON-RPC lines read from a stdio server before giving up.
const MAX_STDIO_LINES: usize = 64;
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

// ---------------------------------------------------------------------- stdio

async fn check_stdio(
    server: &McpServer,
    home: &std::path::Path,
    timeout: Duration,
    redact: Arc<dyn Fn(&str) -> String + Send + Sync>,
) -> McpServerCheck {
    let env = clean_env(server.env.iter().map(|var| (var.key.as_str(), var.value.as_str())));
    let Some(resolved) = resolve_on_path(&server.command, &env) else {
        return McpServerCheck::ended(
            McpServerCheckState::Unreachable,
            Some(redact(&format!("executable \"{}\" was not found on PATH", server.command))),
        );
    };

    let mut command = Command::new(&resolved);
    command
        .args(&server.args)
        .current_dir(home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // Isolate the stdio server in its own process group so wrapper scripts
    // (`sh -c`, `npx`, `uvx`) and all their grandchildren are terminated cleanly
    // on completion or timeout.
    #[cfg(unix)]
    command.process_group(0);
    apply_env(&mut command, &env);

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return McpServerCheck::ended(
                McpServerCheckState::Failed,
                Some(redact(&format!("cannot start MCP server: {error}"))),
            );
        }
    };
    let child_pid = child.id();
    // Declared after `child`, so dropped before it: a check its caller gave up
    // on ends mid-await, and `kill_on_drop` reaches only the group's leader.
    let mut group = GroupGuard(child_pid);

    let mut stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");

    let mut tail = StderrTail::new(Arc::clone(&redact));
    let mut stderr_task = tokio::spawn(async move {
        let mut reader = stderr;
        let mut chunk = [0u8; 1024];
        while let Ok(n) = reader.read(&mut chunk).await {
            if n == 0 {
                break;
            }
            tail.push(&chunk[..n]);
        }
        tail.finish()
    });

    let deadline = tokio::time::Instant::now() + timeout;
    let mut lines = BufReader::new(stdout);

    let outcome: Result<McpServerCheck, (McpServerCheckState, String)> = async {
        write_stdio_json(&mut stdin, &initialize_request(), deadline).await?;
        let init_msg = read_stdio_jsonrpc(&mut lines, 1, deadline).await?;
        let init = parse_initialize_response(&init_msg, redact.as_ref()).map_err(|check| {
            (
                check.state,
                check.error.0.unwrap_or_else(|| "MCP initialize failed".to_string()),
            )
        })?;

        write_stdio_json(&mut stdin, &initialized_notification(), deadline).await?;
        write_stdio_json(&mut stdin, &tools_list_request(), deadline).await?;
        let tools_msg = read_stdio_jsonrpc(&mut lines, 2, deadline).await?;
        let (count, names) = parse_tools_response(&tools_msg, redact.as_ref()).map_err(|check| {
            (
                check.state,
                check.error.0.unwrap_or_else(|| "MCP tools/list failed".to_string()),
            )
        })?;
        Ok(ready_check(init, count, names))
    }
    .await;

    // Close stdin, then stop the whole process group so a wrapper's children
    // (`sh -c`, `npx`, `uvx`) never outlive the check as orphans.
    drop(stdin);
    if outcome.is_ok() {
        let _ = tokio::time::timeout(Duration::from_millis(100), child.wait()).await;
    }
    #[cfg(unix)]
    if let Some(pid) = child_pid {
        droppen_base::procs::stop_group(pid, STDIO_STOP_GRACE).await;
    }
    group.0 = None;
    let _ = child.kill().await;
    let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;

    // Join the stderr task; if something outside the group still holds the
    // pipe past 1 s, abort it and wait for the abort so no task is left behind.
    let stderr_tail = match tokio::time::timeout(Duration::from_secs(1), &mut stderr_task).await {
        Ok(Ok(tail)) => tail,
        Ok(Err(_)) => String::new(),
        Err(_) => {
            stderr_task.abort();
            let _ = stderr_task.await;
            String::new()
        }
    };

    match outcome {
        Ok(check) => check,
        Err((state, base_error)) => {
            let full = if stderr_tail.is_empty() {
                redact(&base_error)
            } else {
                redact(&format!("{base_error}\nstderr: {stderr_tail}"))
            };
            McpServerCheck::ended(state, Some(full))
        }
    }
}

/// Kills a check's process group if the check ends before stopping it itself.
struct GroupGuard(Option<u32>);

impl Drop for GroupGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.0.take() {
            droppen_base::procs::kill_group(pid);
        }
    }
}

/// The redacted tail of a stdio server's stderr, bounded while it streams.
///
/// Nothing is dropped before it is redacted, so a cut never leaves a readable
/// piece of a secret behind. Complete lines are redacted as they arrive and
/// only then trimmed to the last [`MAX_STDERR_BYTES`]; the line still arriving
/// stays raw until its newline. No stored secret spans a newline (header
/// values, env values and URLs are single-line), and neither does a `sk-…`
/// key the pattern layer catches, so each is redacted whole. A single line
/// longer than [`STDERR_REDACT_WINDOW`] is settled at its last whitespace; a
/// run that long with no whitespace in it is left out whole, the rest of its
/// line included, and [`LONG_RUN_OMITTED`] said in its place, so no piece of a
/// value in it is kept: not even of one with spaces in it (a passphrase) that
/// starts in the run and goes on past it. Settling at a whitespace can still
/// cut such a value in two, each half redacted on its own; that boundary is
/// in the module docs.
struct StderrTail {
    redact: Arc<dyn Fn(&str) -> String + Send + Sync>,
    /// Redacted text, trimmed to [`MAX_STDERR_BYTES`] after each settle.
    settled: String,
    /// Raw bytes since the last settle: whole lines, then the one arriving.
    pending: Vec<u8>,
    /// Index of the last newline in `pending`, if any.
    last_newline: Option<usize>,
    /// Dropping the rest of a line whose run was too long to keep.
    skipping: bool,
}

/// What a stderr tail says in place of a run with no whitespace too long to keep.
const LONG_RUN_OMITTED: &str = "[long line omitted]";

impl StderrTail {
    fn new(redact: Arc<dyn Fn(&str) -> String + Send + Sync>) -> Self {
        Self {
            redact,
            settled: String::new(),
            pending: Vec::new(),
            last_newline: None,
            skipping: false,
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        let bytes = if self.skipping {
            match bytes.iter().position(|&b| b == b'\n') {
                Some(at) => {
                    self.skipping = false;
                    &bytes[at..]
                }
                None => return,
            }
        } else {
            bytes
        };
        if let Some(newline) = bytes.iter().rposition(|&b| b == b'\n') {
            self.last_newline = Some(self.pending.len() + newline);
        }
        self.pending.extend_from_slice(bytes);
        if self.pending.len() <= MAX_STDERR_BYTES {
            return;
        }
        let split = match self.last_newline {
            Some(newline) => newline + 1,
            None if self.pending.len() > STDERR_REDACT_WINDOW => match self.pending.iter().rposition(u8::is_ascii_whitespace) {
                Some(space) => space + 1,
                None => {
                    // Cut anywhere, a value in it would leave a piece behind.
                    self.pending.clear();
                    self.settled.push_str(LONG_RUN_OMITTED);
                    self.settled = trim_tail_utf8(&self.settled, MAX_STDERR_BYTES);
                    self.skipping = true;
                    return;
                }
            },
            None => return,
        };
        self.last_newline = None;
        let rest = self.pending.split_off(split);
        let lines = std::mem::replace(&mut self.pending, rest);
        self.settled.push_str(&(self.redact)(&String::from_utf8_lossy(&lines)));
        self.settled = trim_tail_utf8(&self.settled, MAX_STDERR_BYTES);
    }

    fn finish(mut self) -> String {
        let last = std::mem::take(&mut self.pending);
        self.settled.push_str(&(self.redact)(&String::from_utf8_lossy(&last)));
        trim_tail_utf8(&self.settled, MAX_STDERR_BYTES).trim().to_string()
    }
}

/// Keep the trailing at-most `max_bytes` of `text` on a valid UTF-8 boundary.
fn trim_tail_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut start = text.len() - max_bytes;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_string()
}

async fn write_stdio_json(
    stdin: &mut tokio::process::ChildStdin,
    payload: &JsonRpc,
    deadline: tokio::time::Instant,
) -> Result<(), (McpServerCheckState, String)> {
    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
    if remaining.is_zero() {
        return Err((McpServerCheckState::Unreachable, "MCP server check timed out".into()));
    }
    let mut line = serde_json::to_string(payload).map_err(|e| (McpServerCheckState::Failed, e.to_string()))?;
    line.push('\n');
    tokio::time::timeout(remaining, async {
        stdin.write_all(line.as_bytes()).await?;
        stdin.flush().await
    })
    .await
    .map_err(|_| (McpServerCheckState::Unreachable, "MCP server check timed out".into()))?
    .map_err(|error| (McpServerCheckState::Failed, format!("cannot write to MCP server stdin: {error}")))
}

async fn read_stdio_jsonrpc(
    reader: &mut BufReader<tokio::process::ChildStdout>,
    expected_id: i64,
    deadline: tokio::time::Instant,
) -> Result<Value, (McpServerCheckState, String)> {
    for _ in 0..MAX_STDIO_LINES {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err((McpServerCheckState::Unreachable, "MCP server check timed out".into()));
        }
        let mut line = String::new();
        let read = {
            let mut limited = (&mut *reader).take((MAX_RESPONSE_BYTES + 1) as u64);
            tokio::time::timeout(remaining, limited.read_line(&mut line))
                .await
                .map_err(|_| (McpServerCheckState::Unreachable, "MCP server check timed out".into()))?
                .map_err(|error| (McpServerCheckState::Failed, format!("cannot read MCP server stdout: {error}")))?
        };
        if read == 0 {
            return Err((
                McpServerCheckState::Failed,
                "MCP server exited before answering JSON-RPC request".into(),
            ));
        }
        if line.len() > MAX_RESPONSE_BYTES {
            return Err((
                McpServerCheckState::ProtocolError,
                "MCP server stdout line exceeded maximum size".into(),
            ));
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
            return Err((
                McpServerCheckState::ProtocolError,
                "MCP server wrote non-JSON output to stdout".into(),
            ));
        };
        if let Some(matched) = extract_jsonrpc_by_id(value, expected_id) {
            return Ok(matched);
        }
    }
    Err((
        McpServerCheckState::ProtocolError,
        "MCP server sent too many messages without answering request".into(),
    ))
}

#[cfg(test)]
mod tests;
