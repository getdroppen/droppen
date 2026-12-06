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
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

use droppen_base::process_env::{apply_env, clean_env, resolve_on_path};
use droppen_base::text::clip;
use droppen_base::time::iso8601;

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

/// Build the MCP `initialize` JSON-RPC 2.0 request.
fn initialize_request() -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": MCP_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {
                "name": "droppen",
                "version": droppen_http::SERVER_VERSION,
            }
        }
    })
}

/// Build the MCP `notifications/initialized` notification.
fn initialized_notification() -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized"
    })
}

/// Build the MCP `tools/list` JSON-RPC 2.0 request.
fn tools_list_request() -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/list",
        "params": {}
    })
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
    let deadline = tokio::time::Instant::now() + timeout;
    let init_call = match post_http_jsonrpc(http, server, &initialize_request(), 1, None, None, deadline, redact).await
    {
        Ok(call) => call,
        Err(check) => return check,
    };

    let init = match parse_initialize_response(&init_call.body, redact) {
        Ok(summary) => summary,
        Err(check) => {
            close_http_session(http, server, init_call.session_id.as_deref()).await;
            return check;
        }
    };
    let session_id = init_call.session_id;
    let protocol_version = init.protocol_version.clone();

    // Best-effort `notifications/initialized` per MCP Streamable HTTP spec.
    let _ = post_http_notification(
        http,
        server,
        &initialized_notification(),
        session_id.as_deref(),
        protocol_version.as_deref(),
        deadline,
    )
    .await;

    let tools_call = match post_http_jsonrpc(
        http,
        server,
        &tools_list_request(),
        2,
        session_id.as_deref(),
        protocol_version.as_deref(),
        deadline,
        redact,
    )
    .await
    {
        Ok(call) => call,
        Err(check) => {
            close_http_session(http, server, session_id.as_deref()).await;
            return check;
        }
    };

    close_http_session(http, server, session_id.as_deref()).await;

    match parse_tools_response(&tools_call.body, redact) {
        Ok((count, names)) => ready_check(init, count, names),
        Err(check) => check,
    }
}

struct HttpJsonRpcAnswer {
    body: Value,
    session_id: Option<String>,
}

fn attach_server_headers(
    mut req: reqwest::RequestBuilder,
    server: &McpServer,
    session_id: Option<&str>,
    protocol_version: Option<&str>,
) -> reqwest::RequestBuilder {
    req = req
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream");
    if let Some(sid) = session_id {
        req = req.header("mcp-session-id", sid);
    }
    if let Some(ver) = protocol_version {
        req = req.header("mcp-protocol-version", ver);
    }
    for header in &server.headers {
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(header.name.as_bytes()),
            HeaderValue::from_str(&header.value),
        ) {
            req = req.header(name, value);
        }
    }
    req
}

async fn post_http_notification(
    http: &reqwest::Client,
    server: &McpServer,
    payload: &Value,
    session_id: Option<&str>,
    protocol_version: Option<&str>,
    deadline: tokio::time::Instant,
) -> Result<(), ()> {
    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
    if remaining.is_zero() {
        return Err(());
    }
    let req = attach_server_headers(http.post(&server.url), server, session_id, protocol_version)
        .timeout(remaining)
        .json(payload);
    req.send().await.map(|_| ()).map_err(|_| ())
}

async fn close_http_session(http: &reqwest::Client, server: &McpServer, session_id: Option<&str>) {
    let Some(sid) = session_id else { return };
    let req = attach_server_headers(http.delete(&server.url), server, Some(sid), None).timeout(DELETE_SESSION_TIMEOUT);
    let _ = req.send().await;
}

#[allow(clippy::too_many_arguments)]
async fn post_http_jsonrpc(
    http: &reqwest::Client,
    server: &McpServer,
    payload: &Value,
    expected_id: i64,
    session_id: Option<&str>,
    protocol_version: Option<&str>,
    deadline: tokio::time::Instant,
    redact: &(dyn Fn(&str) -> String + Send + Sync),
) -> Result<HttpJsonRpcAnswer, McpServerCheck> {
    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
    if remaining.is_zero() {
        return Err(McpServerCheck::ended(
            McpServerCheckState::Unreachable,
            Some("MCP server check timed out".into()),
        ));
    }

    let req = attach_server_headers(http.post(&server.url), server, session_id, protocol_version)
        .timeout(remaining)
        .json(payload);

    let response = req.send().await.map_err(|error| {
        let safe_url = sanitize_url_for_log(&server.url);
        let safe_err = error.without_url();
        let message = redact(&format!("cannot reach MCP server ({safe_url}): {safe_err}"));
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
        let snippet = read_error_snippet(response, deadline, redact).await;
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
        let snippet = read_error_snippet(response, deadline, redact).await;
        let detail = if snippet.is_empty() {
            format!("MCP endpoint returned HTTP {}", status.as_u16())
        } else {
            format!("MCP endpoint returned HTTP {}: {snippet}", status.as_u16())
        };
        return Err(McpServerCheck::ended(McpServerCheckState::Failed, Some(detail)));
    }

    let body = if content_type.starts_with("text/event-stream") {
        read_sse_jsonrpc(response, expected_id, deadline).await?
    } else if content_type.starts_with("application/json") {
        let (bytes, truncated) = read_bounded_bytes(response, MAX_RESPONSE_BYTES, deadline).await?;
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
            Some(redact(&format!(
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

async fn read_error_snippet(
    response: reqwest::Response,
    deadline: tokio::time::Instant,
    redact: &(dyn Fn(&str) -> String + Send + Sync),
) -> String {
    let Ok((bytes, truncated)) = read_bounded_bytes(response, MAX_ERROR_SNIPPET_READ_BYTES, deadline).await else {
        return String::new();
    };
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    // If we stopped before EOF at the read ceiling, drop any trailing partial
    // non-whitespace fragment so a secret cut across the read ceiling cannot
    // survive as an unredacted prefix after whitespace collapse.
    if truncated {
        if let Some(last_ws) = text.rfind(char::is_whitespace) {
            text.truncate(last_ws);
        } else {
            text.clear();
        }
    }
    // Always redact BEFORE collapsing whitespace and BEFORE clipping to 512 B.
    let redacted = redact(&text);
    let collapsed: String = redacted.split_whitespace().collect::<Vec<_>>().join(" ");
    clip(&collapsed, MAX_ERROR_SNIPPET_BYTES)
}

/// Read up to `limit` bytes from `response`, returning `(bytes, truncated)`
/// where `truncated` is `true` if the upstream sent at least `limit + 1` bytes.
async fn read_bounded_bytes(
    mut response: reqwest::Response,
    limit: usize,
    deadline: tokio::time::Instant,
) -> Result<(Vec<u8>, bool), McpServerCheck> {
    let mut buf = Vec::new();
    let mut truncated = false;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(McpServerCheck::ended(
                McpServerCheckState::Unreachable,
                Some("MCP server response timed out".into()),
            ));
        }
        let next = tokio::time::timeout(remaining, response.chunk()).await.map_err(|_| {
            McpServerCheck::ended(
                McpServerCheckState::Unreachable,
                Some("MCP server response timed out".into()),
            )
        })?;
        match next {
            Ok(Some(chunk)) => {
                let space = limit.saturating_sub(buf.len());
                if chunk.len() > space {
                    buf.extend_from_slice(&chunk[..space]);
                    truncated = true;
                    break;
                }
                buf.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            Err(_) => {
                return Err(McpServerCheck::ended(
                    McpServerCheckState::Unreachable,
                    Some("connection interrupted while reading MCP server response".into()),
                ));
            }
        }
    }
    Ok((buf, truncated))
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
    payload: &Value,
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
mod tests {
    use std::sync::{Arc, Mutex};

    use gotcha::axum::http::{HeaderMap, StatusCode};
    use gotcha::axum::response::IntoResponse;
    use gotcha::axum::routing::post;
    use gotcha::axum::{Json, Router};

    use super::*;
    use crate::mcp::store::HttpHeader;
    use droppen_base::env_block::EnvVar;
    use droppen_base::process_env::redact_values_and_secrets;

    /// A client for the tests' own servers on this computer: no proxy.
    fn local_client() -> reqwest::Client {
        reqwest::Client::builder().no_proxy().build().expect("client")
    }

    fn http_server(url: String, headers: Vec<(&str, &str)>) -> McpServer {
        McpServer {
            id: "example-memory".into(),
            name: "Example Memory".into(),
            enabled: true,
            transport: McpTransport::Http,
            agents: vec![],
            url,
            headers: headers
                .into_iter()
                .map(|(n, v)| HttpHeader {
                    name: n.into(),
                    value: v.into(),
                })
                .collect(),
            command: String::new(),
            args: vec![],
            env: vec![],
            timeout_secs: Some(5),
            last_check: None,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    async fn spawn_router(app: Router) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let handle = tokio::spawn(async move {
            let _ = gotcha::axum::serve(listener, app).await;
        });
        (format!("http://{addr}/mcp"), handle)
    }

    #[tokio::test]
    async fn http_json_and_sse_checks_succeed_and_send_configured_headers() {
        let seen_auth = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_delete = Arc::new(Mutex::new(false));
        let auth_clone = seen_auth.clone();
        let delete_clone = seen_delete.clone();

        let app = Router::new().route(
            "/mcp",
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let auth_clone = auth_clone.clone();
                async move {
                    if let Some(auth) = headers.get("authorization").and_then(|v| v.to_str().ok()) {
                        auth_clone.lock().unwrap().push(auth.to_string());
                    }
                    let method = body["method"].as_str().unwrap_or("");
                    match method {
                        "initialize" => (
                            StatusCode::OK,
                            [("mcp-session-id", "sess-check-1")],
                            Json(json!({
                                "jsonrpc": "2.0",
                                "id": 1,
                                "result": {
                                    "protocolVersion": "2025-03-26",
                                    "serverInfo": { "name": "example-memory", "version": "1.0.0" },
                                    "capabilities": { "tools": {} }
                                }
                            })),
                        )
                            .into_response(),
                        "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
                        "tools/list" => {
                            assert_eq!(
                                headers.get("mcp-session-id").and_then(|v| v.to_str().ok()),
                                Some("sess-check-1")
                            );
                            let sse = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\n\nevent: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"tools\":[{\"name\":\"recall\"},{\"name\":\"record\"}]}}\n\n";
                            (StatusCode::OK, [("content-type", "text/event-stream")], sse).into_response()
                        }
                        _ => StatusCode::BAD_REQUEST.into_response(),
                    }
                }
            })
            .delete(move |headers: HeaderMap| {
                let delete_clone = delete_clone.clone();
                async move {
                    if headers.get("mcp-session-id").and_then(|v| v.to_str().ok()) == Some("sess-check-1") {
                        *delete_clone.lock().unwrap() = true;
                    }
                    StatusCode::NO_CONTENT
                }
            }),
        );

        let (url, task) = spawn_router(app).await;
        let server = http_server(url, vec![("Authorization", "Bearer example-chk-aaaaaaaa")]);
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let secrets = server.secret_values();
        let result = check_server(&client, &server, &std::env::temp_dir(), move |t| {
            redact_values_and_secrets(t, secrets.iter().map(String::as_str))
        })
        .await;
        task.abort();

        assert_eq!(result.state, McpServerCheckState::Ready, "{result:?}");
        assert_eq!(result.server_name.0.as_deref(), Some("example-memory"));
        assert_eq!(result.server_version.0.as_deref(), Some("1.0.0"));
        assert_eq!(result.protocol_version.0.as_deref(), Some("2025-03-26"));
        assert_eq!(result.tool_count.0, Some(2));
        assert_eq!(result.tool_names.0, Some(vec!["recall".to_string(), "record".to_string()]));
        assert!(seen_auth.lock().unwrap().iter().all(|v| v == "Bearer example-chk-aaaaaaaa"));
        assert!(*seen_delete.lock().unwrap(), "DELETE closed the check session");
    }

    #[tokio::test]
    async fn http_401_classifies_as_auth_error_and_redacts_reflected_secret() {
        let app = Router::new().route(
            "/mcp",
            post(|headers: HeaderMap| async move {
                let echoed = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                let bare = echoed.strip_prefix("Bearer ").unwrap_or(echoed);
                (
                    StatusCode::UNAUTHORIZED,
                    format!("invalid token: {bare} (header={echoed})"),
                )
            }),
        );

        let (url, task) = spawn_router(app).await;
        let secret = "example-ref-bbbbbbbb";
        let server = http_server(url, vec![("Authorization", &format!("Bearer {secret}"))]);
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let secrets = server.secret_values();
        let result = check_server(&client, &server, &std::env::temp_dir(), move |t| {
            redact_values_and_secrets(t, secrets.iter().map(String::as_str))
        })
        .await;
        task.abort();

        assert_eq!(result.state, McpServerCheckState::AuthError);
        let error = result.error.0.expect("error message");
        assert!(error.contains("401"), "{error}");
        assert!(!error.contains(secret), "reflected secret leaked: {error}");
        assert!(error.contains("[redacted]"), "{error}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stdio_check_runs_handshake_and_redacts_stderr_secrets_on_failure() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ok_script = dir.path().join("fake-mcp-ok.sh");
        std::fs::write(
            &ok_script,
            r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26","serverInfo":{"name":"example-stdio","version":"0.1.0"},"capabilities":{"tools":{}}}}'
      ;;
    *'"method":"tools/list"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"ping"}]}}'
      exit 0
      ;;
  esac
done
"#,
        )
        .expect("write ok script");

        let client = local_client();
        let ok_server = McpServer {
            id: "example-stdio".into(),
            name: "Example Stdio".into(),
            enabled: true,
            transport: McpTransport::Stdio,
            agents: vec![],
            url: String::new(),
            headers: vec![],
            command: "/bin/sh".into(),
            args: vec![ok_script.to_string_lossy().into_owned()],
            env: vec![EnvVar {
                key: "EXAMPLE_TOKEN".into(),
                value: "example-std-cccccccc".into(),
            }],
            timeout_secs: Some(5),
            last_check: None,
            created_at: String::new(),
            updated_at: String::new(),
        };
        let secrets = ok_server.secret_values();
        let ok_res = check_server(&client, &ok_server, &std::env::temp_dir(), move |t| {
            redact_values_and_secrets(t, secrets.iter().map(String::as_str))
        })
        .await;
        assert_eq!(ok_res.state, McpServerCheckState::Ready, "{ok_res:?}");
        assert_eq!(ok_res.server_name.0.as_deref(), Some("example-stdio"));
        assert_eq!(ok_res.tool_count.0, Some(1));
        assert_eq!(ok_res.tool_names.0, Some(vec!["ping".to_string()]));

        // A failing stdio server echoing its env secret to stderr has that secret scrubbed.
        let fail_script = dir.path().join("fake-mcp-fail.sh");
        std::fs::write(
            &fail_script,
            "#!/bin/sh\necho \"auth failed for $EXAMPLE_TOKEN\" >&2\nexit 1\n",
        )
        .expect("write fail script");
        let fail_server = McpServer {
            args: vec![fail_script.to_string_lossy().into_owned()],
            ..ok_server
        };
        let secrets = fail_server.secret_values();
        let fail_res = check_server(&client, &fail_server, &std::env::temp_dir(), move |t| {
            redact_values_and_secrets(t, secrets.iter().map(String::as_str))
        })
        .await;
        assert_eq!(fail_res.state, McpServerCheckState::Failed);
        let err = fail_res.error.0.expect("error");
        assert!(!err.contains("example-std-cccccccc"), "stderr secret leaked: {err}");
        assert!(err.contains("[redacted]"), "{err}");
    }

    #[tokio::test]
    async fn http_check_redacts_boundary_spanning_and_encoded_secrets_and_rejects_redirect_oversize_and_truncated_sse() {
        let secret = "example-bnd-0123456789abcdef0123";
        let spaced_secret = "example-spc  with  spaces";
        let encoded_query = "example%2Fqry%2Fffffffff";

        let app = Router::new()
            .route(
                "/auth-boundary",
                post({
                    let secret = secret.to_string();
                    move || {
                        let secret = secret.clone();
                        async move {
                            // `secret` starts at byte 500, so its first 12 bytes sit
                            // before the 512-byte snippet bound and the rest after it;
                            // `spaced_secret` (consecutive spaces) opens the body.
                            let pad = "A".repeat(467);
                            (
                                StatusCode::UNAUTHORIZED,
                                format!("{spaced_secret} {pad} token={secret} trailing"),
                            )
                        }
                    }
                }),
            )
            .route(
                "/redirect",
                post(|| async { (StatusCode::FOUND, [("location", "https://other.example.test/mcp")], "moved") }),
            )
            .route(
                "/oversize",
                post(|| async {
                    (
                        StatusCode::OK,
                        [("content-type", "application/json")],
                        "x".repeat(MAX_RESPONSE_BYTES + 64),
                    )
                }),
            )
            .route(
                "/truncated-sse",
                post(|| async {
                    (
                        StatusCode::OK,
                        [("content-type", "text/event-stream")],
                        "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\n\n",
                    )
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            let _ = gotcha::axum::serve(listener, app).await;
        });

        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("client");

        // 1. M1: secret spanning byte 512 + secret with consecutive spaces redacted BEFORE collapse & clip.
        let bearer_header = format!("Bearer {secret}");
        let auth_server = http_server(
            format!("http://{addr}/auth-boundary"),
            vec![("Authorization", bearer_header.as_str()), ("X-Spaced", spaced_secret)],
        );
        let secrets = auth_server.secret_values();
        let res = check_server(&client, &auth_server, &std::env::temp_dir(), move |t| {
            redact_values_and_secrets(t, secrets.iter().map(String::as_str))
        })
        .await;
        assert_eq!(res.state, McpServerCheckState::AuthError);
        let err = res.error.0.expect("error");
        assert!(!err.contains("example-bnd-"), "boundary-spanning secret prefix leaked: {err}");
        assert!(!err.contains("example-spc"), "spaced secret leaked after collapse: {err}");
        assert!(err.contains("token=[redacted]"), "the secret is redacted whole, then clipped: {err}");

        // 2. M2: unreachable URL with a percent-encoded query secret. The
        //    redactor knows only the decoded form, as before the fix: the
        //    error must not carry the URL at all.
        let dead_server = http_server(
            format!("http://127.0.0.1:1/mcp?api_key={encoded_query}"),
            vec![],
        );
        let decoded_only = redactor(&["example/qry/ffffffff"]);
        let res = check_server(&client, &dead_server, &std::env::temp_dir(), move |t| decoded_only(t)).await;
        assert_eq!(res.state, McpServerCheckState::Unreachable);
        let err = res.error.0.expect("error");
        assert!(!err.contains(encoded_query), "encoded query secret leaked: {err}");
        assert!(!err.contains("example/qry/ffffffff"), "decoded query secret leaked: {err}");

        // 3. L3: 3xx redirect -> ProtocolError.
        let redir_server = http_server(format!("http://{addr}/redirect"), vec![]);
        let res = check_server(&client, &redir_server, &std::env::temp_dir(), |t| t.to_string()).await;
        assert_eq!(res.state, McpServerCheckState::ProtocolError, "{res:?}");

        // 4. L3: > 1 MiB JSON response -> ProtocolError naming the limit.
        let big_server = http_server(format!("http://{addr}/oversize"), vec![]);
        let res = check_server(&client, &big_server, &std::env::temp_dir(), |t| t.to_string()).await;
        assert_eq!(res.state, McpServerCheckState::ProtocolError, "{res:?}");
        assert!(res.error.0.as_deref().is_some_and(|e| e.contains("1 MiB")), "{res:?}");

        // 5. L3: SSE ending without matching JSON-RPC id -> ProtocolError.
        let sse_server = http_server(format!("http://{addr}/truncated-sse"), vec![]);
        let res = check_server(&client, &sse_server, &std::env::temp_dir(), |t| t.to_string()).await;
        assert_eq!(res.state, McpServerCheckState::ProtocolError, "{res:?}");
    }

    /// An SSE stream that never sends the answer stops being read at 1 MiB,
    /// well before the check's timeout, instead of buffering without bound.
    #[tokio::test]
    async fn http_sse_stream_is_cut_at_1_mib_without_waiting_for_the_timeout() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let upstream = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let mut request = [0u8; 4096];
            let _ = socket.read(&mut request).await;
            socket
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n")
                .await
                .expect("head");
            let event = b"data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\n\n";
            let mut sent = 0;
            while sent <= MAX_RESPONSE_BYTES + event.len() {
                if socket.write_all(event).await.is_err() {
                    return;
                }
                sent += event.len();
            }
            // Hold the stream open: only the 1 MiB bound can end the read.
            tokio::time::sleep(Duration::from_secs(30)).await;
        });

        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("client");
        let server = McpServer {
            timeout_secs: Some(20),
            ..http_server(format!("http://{addr}/mcp"), vec![])
        };
        let started = std::time::Instant::now();
        let res = check_server(&client, &server, &std::env::temp_dir(), |t| t.to_string()).await;
        upstream.abort();
        assert_eq!(res.state, McpServerCheckState::ProtocolError, "{res:?}");
        assert!(started.elapsed() < Duration::from_secs(10), "cut by size, not by the timeout: {:?}", started.elapsed());
    }

    /// Redact closure over `secrets` plus the `sk-…` pattern layer, as the
    /// check route builds it.
    fn redactor(secrets: &[&str]) -> Arc<dyn Fn(&str) -> String + Send + Sync> {
        let secrets: Vec<String> = secrets.iter().map(|s| (*s).to_string()).collect();
        Arc::new(move |text: &str| redact_values_and_secrets(text, secrets.iter().map(String::as_str)))
    }

    /// Whether `text` shows any `window`-byte piece of `secret`.
    fn shows_piece_of(text: &str, secret: &str, window: usize) -> bool {
        secret.as_bytes().windows(window).any(|piece| text.contains(std::str::from_utf8(piece).expect("ascii")))
    }

    #[test]
    fn stderr_tail_never_cuts_a_secret_into_a_readable_piece() {
        let secret = "example-tail-0123456789abcdef012";
        // An unknown `sk-` key only the pattern layer knows.
        let unknown = "sk-ant-api03-example0123456789abcdefghij";
        // `trail` puts the last-8-KiB cut inside the secret (7790), inside the
        // unknown key (7830), or past both (8172).
        for chunk in [1usize, 7, 1000, 1024, 4096] {
            for lead in [0usize, 8150, 8170, 8180, 16_380, 24_560] {
                for trail in [7790usize, 7830, 8172] {
                    let mut stream = Vec::new();
                    stream.extend(std::iter::repeat_n(b'a', lead));
                    stream.extend_from_slice(format!("\nfailed {secret} and {unknown}\n").as_bytes());
                    stream.extend(std::iter::repeat_n(b'z', trail));
                    stream.push(b'\n');
                    stream.extend(std::iter::repeat_n(b'y', 300));
                    let mut tail = StderrTail::new(redactor(&[secret]));
                    for piece in stream.chunks(chunk) {
                        tail.push(piece);
                    }
                    let out = tail.finish();
                    let case = format!("chunk={chunk} lead={lead} trail={trail}");
                    assert!(out.len() <= MAX_STDERR_BYTES, "{case}: {} bytes", out.len());
                    assert!(!shows_piece_of(&out, secret, 10), "{case}: {out}");
                    assert!(!shows_piece_of(&out, &unknown[7..], 10), "{case}: {out}");
                    assert!(out.ends_with(&"y".repeat(300)), "{case}: the newest bytes are kept");
                }
            }
        }

        // One line longer than the window, no newline, with the keys arriving
        // as it overflows: settled at its last whitespace, so neither is cut.
        for chunk in [1usize, 7, 1024] {
            let mut tail = StderrTail::new(redactor(&[secret]));
            let line = format!("{} {secret} {unknown} {}", "b".repeat(STDERR_REDACT_WINDOW - 10), "c".repeat(100));
            for piece in line.as_bytes().chunks(chunk) {
                tail.push(piece);
            }
            let out = tail.finish();
            assert!(!shows_piece_of(&out, secret, 10), "chunk={chunk}: {out}");
            assert!(!shows_piece_of(&out, &unknown[7..], 10), "chunk={chunk}: {out}");
        }

        // A run with no whitespace at all that outgrows the window, a key
        // across the point where it does or after it: the run is left out
        // whole, the rest of it too, and what follows its newline is kept.
        for chunk in [1usize, 7, 1024] {
            for lead in [STDERR_REDACT_WINDOW - 10, STDERR_REDACT_WINDOW - 30, STDERR_REDACT_WINDOW + 50] {
                let mut tail = StderrTail::new(redactor(&[secret]));
                let line = format!("{}{secret}{unknown}{}\n{}", "b".repeat(lead), "c".repeat(9000), "y".repeat(300));
                for piece in line.as_bytes().chunks(chunk) {
                    tail.push(piece);
                }
                let out = tail.finish();
                let case = format!("chunk={chunk} lead={lead}");
                assert!(!shows_piece_of(&out, secret, 10), "{case}: {out}");
                assert!(!shows_piece_of(&out, &unknown[7..], 10), "{case}: {out}");
                assert!(out.contains(LONG_RUN_OMITTED), "{case}: says what it left out");
                assert!(out.ends_with(&"y".repeat(300)), "{case}: the next line is kept");
            }
        }

        // r3 L2: a value with spaces in it (a passphrase) right after such a
        // run: no word of it survives, the rest of the line goes with the run.
        // (The run outgrows the window before the value arrives; a cut that
        // falls inside the value is the documented boundary.)
        let phrase = "example-phrase wordAAAA1 wordBBBB2 wordCCCC3 wordDDDD4";
        for chunk in [1usize, 7, 256] {
            for lead in [STDERR_REDACT_WINDOW + 300, STDERR_REDACT_WINDOW + 2000] {
                let mut tail = StderrTail::new(redactor(&[phrase]));
                let line = format!("{}{phrase} and more\n{}", "b".repeat(lead), "y".repeat(300));
                for piece in line.as_bytes().chunks(chunk) {
                    tail.push(piece);
                }
                let out = tail.finish();
                let case = format!("chunk={chunk} lead={lead}");
                for word in phrase.split(' ') {
                    assert!(!out.contains(word), "{case}: {word} kept: {out}");
                }
                assert!(out.contains(LONG_RUN_OMITTED) && out.ends_with(&"y".repeat(300)), "{case}: {out}");
            }
        }

        // Multi-byte characters split across reads survive intact in a long
        // line that is settled at its whitespace.
        let mut tail = StderrTail::new(redactor(&[]));
        let text = format!("{} ", "é".repeat(99)).repeat(200);
        for piece in text.as_bytes().chunks(1023) {
            tail.push(piece);
        }
        let out = tail.finish();
        assert!(!out.contains('\u{fffd}'), "no replacement characters from split reads");
        assert!(out.chars().all(|c| c == 'é' || c == ' '));
    }

    /// A stdio server running `script` with `/bin/sh`, with one env secret.
    /// The script is read by the shell, not executed: executing a file just
    /// written can fail with ETXTBSY while another test's fork still holds a
    /// copy of its write descriptor.
    #[cfg(unix)]
    fn stdio_server(dir: &std::path::Path, name: &str, script: &str, secret: &str, timeout_secs: u32) -> McpServer {
        let path = dir.join(name);
        std::fs::write(&path, script).expect("write script");
        McpServer {
            id: "example-stdio".into(),
            name: "example-stdio".into(),
            enabled: true,
            transport: McpTransport::Stdio,
            agents: vec![],
            url: String::new(),
            headers: vec![],
            command: "/bin/sh".into(),
            args: vec![path.to_string_lossy().into_owned()],
            env: vec![EnvVar {
                key: "EXAMPLE_TOKEN".into(),
                value: secret.into(),
            }],
            timeout_secs: Some(timeout_secs),
            last_check: None,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    /// M1: stderr prints a 32-byte secret, then 8172 bytes of filler, so the
    /// last 8 KiB start 12 bytes into the secret.
    #[cfg(unix)]
    #[tokio::test]
    async fn stdio_check_redacts_stderr_before_keeping_its_last_8_kib() {
        let dir = tempfile::tempdir().expect("tempdir");
        let secret = "example-tail-0123456789abcdef012";
        let server = stdio_server(
            dir.path(),
            "stderr-boundary.sh",
            "#!/bin/sh\nprintf '%s' \"$EXAMPLE_TOKEN\" >&2\nhead -c 8172 /dev/zero | tr '\\0' 'x' >&2\nexit 1\n",
            secret,
            5,
        );
        let secrets = server.secret_values();
        let res = check_server(&local_client(), &server, &std::env::temp_dir(), move |t| {
            redact_values_and_secrets(t, secrets.iter().map(String::as_str))
        })
        .await;
        assert_eq!(res.state, McpServerCheckState::Failed);
        let err = res.error.0.expect("error");
        assert!(!shows_piece_of(&err, secret, 10), "stderr boundary suffix leaked: {err}");
        assert!(err.contains("stderr: [redacted]x"), "{err}");
    }

    /// L5: stdout writes more than 1 MiB without a newline and stays open: the
    /// read stops at the bound instead of growing until the timeout.
    #[cfg(unix)]
    #[tokio::test]
    async fn stdio_check_bounds_a_stdout_line_without_waiting_for_the_timeout() {
        let dir = tempfile::tempdir().expect("tempdir");
        let server = stdio_server(
            dir.path(),
            "giant-stdout.sh",
            "#!/bin/sh\nhead -c 1100000 /dev/zero | tr '\\0' 'a'\nsleep 30\n",
            "example-giant-aaaaaaaa",
            20,
        );
        let started = std::time::Instant::now();
        let res = check_server(&local_client(), &server, &std::env::temp_dir(), |t| t.to_string()).await;
        assert_eq!(res.state, McpServerCheckState::ProtocolError, "{res:?}");
        assert!(started.elapsed() < Duration::from_secs(10), "cut by size, not by the timeout: {:?}", started.elapsed());
    }

    /// M4: a wrapper starts a background grandchild and hangs; once the check
    /// times out, the whole process group is gone, grandchild included.
    #[cfg(unix)]
    #[tokio::test]
    async fn stdio_check_stops_the_whole_process_group_on_timeout() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = dir.path().join("grandchild.pid");
        let server = stdio_server(
            dir.path(),
            "hang-grandchild.sh",
            &format!("#!/bin/sh\nsleep 60 &\necho $! > \"{}\"\nsleep 60\n", pid_file.display()),
            "example-hang-aaaaaaaa",
            1,
        );
        let res = check_server(&local_client(), &server, &std::env::temp_dir(), |t| t.to_string()).await;
        assert_eq!(res.state, McpServerCheckState::Unreachable, "{res:?}");

        let grandchild_pid: i32 = std::fs::read_to_string(&pid_file)
            .expect("grandchild pid written")
            .trim()
            .parse()
            .expect("numeric pid");
        // Give the kernel a brief moment to reap the killed grandchild.
        let mut alive = true;
        for _ in 0..20 {
            // SAFETY: signal 0 probes whether the grandchild pid still exists.
            let rc = unsafe { libc::kill(grandchild_pid as libc::pid_t, 0) };
            if rc != 0 {
                alive = false;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        if alive {
            // Clean up before failing so the test never leaves an orphan.
            // SAFETY: the pid this test's own script wrote.
            unsafe { libc::kill(grandchild_pid as libc::pid_t, libc::SIGKILL) };
        }
        assert!(!alive, "grandchild pid {grandchild_pid} must be terminated with its process group");
    }

    /// N2: the caller drops a running check (its request went away): the
    /// whole process group goes with it, grandchild included.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_cancelled_stdio_check_kills_the_whole_process_group() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = dir.path().join("grandchild.pid");
        let server = stdio_server(
            dir.path(),
            "hang-grandchild.sh",
            &format!("#!/bin/sh\nsleep 60 &\necho $! > \"{}\"\nsleep 60\n", pid_file.display()),
            "example-cancel-aaaaaaaa",
            30,
        );
        let client = local_client();
        // Boxed so that dropping it drops the check itself, not a pin to it.
        let home = std::env::temp_dir();
        let mut check = Box::pin(check_server(&client, &server, &home, |t| t.to_string()));
        let grandchild_pid: i32 = loop {
            tokio::select! {
                res = &mut check => panic!("the check must still be running: {res:?}"),
                () = tokio::time::sleep(Duration::from_millis(25)) => {}
            }
            if let Some(pid) = std::fs::read_to_string(&pid_file).ok().and_then(|pid| pid.trim().parse().ok()) {
                break pid;
            }
        };
        drop(check);

        let mut alive = true;
        for _ in 0..40 {
            // SAFETY: signal 0 probes whether the grandchild pid still exists.
            if unsafe { libc::kill(grandchild_pid as libc::pid_t, 0) } != 0 {
                alive = false;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        if alive {
            // SAFETY: the pid this test's own script wrote.
            unsafe { libc::kill(grandchild_pid as libc::pid_t, libc::SIGKILL) };
        }
        assert!(!alive, "grandchild pid {grandchild_pid} must die when the check is dropped");
    }

    /// A stdio server is checked in this server's home directory, where a
    /// session's hosted one runs too, not wherever this server was started.
    #[tokio::test]
    async fn a_stdio_check_runs_in_the_home_directory() {
        let home = tempfile::tempdir().expect("home");
        let script = home.path().join("where.sh");
        std::fs::write(
            &script,
            r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26","serverInfo":{"name":"example-stdio","version":"%s"},"capabilities":{"tools":{}}}}\n' "$(pwd -P)"
      ;;
    *'"method":"tools/list"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"tools":[]}}'
      exit 0
      ;;
  esac
done
"#,
        )
        .expect("script");
        let mut server = http_server(String::new(), vec![]);
        server.transport = McpTransport::Stdio;
        server.command = "/bin/sh".into();
        server.args = vec![script.to_string_lossy().into_owned()];
        let res = check_server(&local_client(), &server, home.path(), |t| t.to_string()).await;
        assert_eq!(res.state, McpServerCheckState::Ready, "{res:?}");
        let here = std::fs::canonicalize(home.path()).expect("home");
        assert_eq!(res.server_version.0.as_deref(), here.to_str(), "it ran in the home directory");
    }

    /// A URL names this computer by its host as written; a name is not
    /// looked up.
    #[test]
    fn a_url_names_this_computer_by_its_host_as_written() {
        use crate::mcp::is_loopback_url as here;
        for url in [
            "http://127.0.0.1/mcp",
            "http://127.5.6.7:8080/mcp",
            "https://[::1]:9/mcp",
            "http://[::ffff:127.0.0.1]/mcp",
            "http://localhost/mcp",
            "http://LOCALHOST:3000/mcp",
            "http://api.localhost/mcp",
            "http://localhost./mcp",
            "http://user:pass@127.0.0.1/mcp",
            "http://0.0.0.0:8000/mcp",
            "http://[::]:8000/mcp",
            "http://[::ffff:0.0.0.0]/mcp",
        ] {
            assert!(here(url), "{url}");
        }
        for url in [
            "http://example.test/mcp",
            "http://128.0.0.1/mcp",
            "http://[::2]/mcp",
            "http://localhost.example.test/mcp",
            "http://evillocalhost/mcp",
            "http://0.0.0.1/mcp",
            "http://10.0.0.1/mcp",
            "not a url",
            "",
        ] {
            assert!(!here(url), "{url}");
        }
    }

    /// A check of a server on this computer takes no proxy, though the
    /// environment names one: the proxy could not reach it, and would be
    /// handed its credentials. One of a server away from it takes the
    /// user's.
    #[tokio::test]
    async fn a_check_of_a_server_on_this_computer_takes_no_proxy() {
        use crate::mcp::behind_a_proxy;
        if let Some(seen) = behind_a_proxy::rerun("mcp::check::tests::a_check_of_a_server_on_this_computer_takes_no_proxy") {
            assert!(
                seen.iter().all(|request| ["127.0.0.1", "localhost", "0.0.0.0", "cccccccc"].iter().all(|here| !request.contains(here))),
                "nothing for this computer reached the proxy: {seen:?}"
            );
            assert!(seen.iter().any(|request| request.contains("example.test")), "a server away from it went through it: {seen:?}");
            return;
        }
        let url = behind_a_proxy::example_server().await;
        let home = tempfile::tempdir().expect("tempdir");
        let paths = droppen_instance::paths::Paths::for_instance(home.path().to_path_buf(), "default");
        let mcp = crate::mcp::McpServers::new(Arc::new(paths));
        for here in [url.clone(), url.replace("127.0.0.1", "localhost"), url.replace("127.0.0.1", "0.0.0.0")] {
            let server = http_server(here.clone(), vec![("Authorization", "Bearer example-check-cccccccc")]);
            let res = check_server(mcp.http_for(&server.url), &server, &std::env::temp_dir(), |t| t.to_string()).await;
            assert_eq!(res.state, McpServerCheckState::Ready, "{here}: {res:?}");
        }
        let away = http_server("http://example.test/mcp".into(), vec![("Authorization", "Bearer example-away-dddddddd")]);
        let _ = check_server(mcp.http_for(&away.url), &away, &std::env::temp_dir(), |t| t.to_string()).await;
        behind_a_proxy::done();
    }
}
