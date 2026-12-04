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
use std::time::Duration;

use gotcha::axum::http::header::{HeaderName, HeaderValue};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

use droppen_base::process_env::{apply_env, clean_env, resolve_on_path};
use droppen_base::text::clip;
use droppen_base::time::iso8601;

use super::store::{
    McpServer, McpServerCheck, McpServerCheckState, McpTransport, MAX_CHECK_TOOLS, MAX_CHECK_WORD,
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
/// Maximum stderr bytes retained from a stdio server check.
const MAX_STDERR_BYTES: usize = 8 * 1024;
/// Maximum JSON-RPC lines read from a stdio server before giving up.
const MAX_STDIO_LINES: usize = 64;
/// Best-effort timeout for closing an HTTP MCP session (`DELETE`).
const DELETE_SESSION_TIMEOUT: Duration = Duration::from_secs(2);

/// Run a read-only connectivity check (`initialize` + `tools/list`) against
/// `server`, redacting all server-supplied strings and diagnostics through
/// `redact`.
pub async fn check_server(
    http: &reqwest::Client,
    server: &McpServer,
    redact: impl Fn(&str) -> String + Send + Sync,
) -> McpServerCheck {
    let timeout = Duration::from_secs(u64::from(server.effective_timeout_secs().min(MAX_CHECK_TIMEOUT_SECS)));
    match server.transport {
        McpTransport::Http => check_http(http, server, timeout, &redact).await,
        McpTransport::Stdio => check_stdio(server, timeout, &redact).await,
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
        let message = redact(&format!("cannot reach MCP server: {error}"));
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
        read_sse_jsonrpc(response, expected_id, deadline, redact).await?
    } else if content_type.starts_with("application/json") {
        let bytes = read_bounded_bytes(response, MAX_RESPONSE_BYTES, deadline).await?;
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
    let Ok(bytes) = read_bounded_bytes(response, MAX_ERROR_SNIPPET_BYTES, deadline).await else {
        return String::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    let collapsed: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    clip(&redact(&collapsed), MAX_ERROR_SNIPPET_BYTES)
}

async fn read_bounded_bytes(
    mut response: reqwest::Response,
    limit: usize,
    deadline: tokio::time::Instant,
) -> Result<Vec<u8>, McpServerCheck> {
    let mut buf = Vec::new();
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
                let take = (limit.saturating_sub(buf.len())).min(chunk.len());
                buf.extend_from_slice(&chunk[..take]);
                if buf.len() >= limit {
                    break;
                }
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
    Ok(buf)
}

/// Incrementally read a `text/event-stream` response until a JSON-RPC message
/// matching `expected_id` arrives, stopping immediately so open SSE streams do
/// not hang the check.
async fn read_sse_jsonrpc(
    mut response: reqwest::Response,
    expected_id: i64,
    deadline: tokio::time::Instant,
    _redact: &(dyn Fn(&str) -> String + Send + Sync),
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
    timeout: Duration,
    redact: &(dyn Fn(&str) -> String + Send + Sync),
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
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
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

    let mut stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");

    let stderr_task = tokio::spawn(async move {
        let mut reader = stderr;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 1024];
        while let Ok(n) = reader.read(&mut chunk).await {
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            if buf.len() > MAX_STDERR_BYTES {
                let drop_len = buf.len() - MAX_STDERR_BYTES;
                buf.drain(..drop_len);
            }
        }
        String::from_utf8_lossy(&buf).trim().to_string()
    });

    let deadline = tokio::time::Instant::now() + timeout;
    let mut lines = BufReader::new(stdout);

    let outcome: Result<McpServerCheck, (McpServerCheckState, String)> = async {
        write_stdio_json(&mut stdin, &initialize_request(), deadline).await?;
        let init_msg = read_stdio_jsonrpc(&mut lines, 1, deadline).await?;
        let init = parse_initialize_response(&init_msg, redact).map_err(|check| {
            (
                check.state,
                check.error.0.unwrap_or_else(|| "MCP initialize failed".to_string()),
            )
        })?;

        write_stdio_json(&mut stdin, &initialized_notification(), deadline).await?;
        write_stdio_json(&mut stdin, &tools_list_request(), deadline).await?;
        let tools_msg = read_stdio_jsonrpc(&mut lines, 2, deadline).await?;
        let (count, names) = parse_tools_response(&tools_msg, redact).map_err(|check| {
            (
                check.state,
                check.error.0.unwrap_or_else(|| "MCP tools/list failed".to_string()),
            )
        })?;
        Ok(ready_check(init, count, names))
    }
    .await;

    drop(stdin);
    let _ = child.kill().await;
    let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
    let stderr_tail = tokio::time::timeout(Duration::from_secs(1), stderr_task)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();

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
        let read = tokio::time::timeout(remaining, reader.read_line(&mut line))
            .await
            .map_err(|_| (McpServerCheckState::Unreachable, "MCP server check timed out".into()))?
            .map_err(|error| (McpServerCheckState::Failed, format!("cannot read MCP server stdout: {error}")))?;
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
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let secrets = server.secret_values();
        let result = check_server(&client, &server, |t| {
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
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let secrets = server.secret_values();
        let result = check_server(&client, &server, |t| {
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
        use std::os::unix::fs::PermissionsExt;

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
        std::fs::set_permissions(&ok_script, std::fs::Permissions::from_mode(0o755)).expect("chmod");

        let client = reqwest::Client::new();
        let ok_server = McpServer {
            id: "example-stdio".into(),
            name: "Example Stdio".into(),
            enabled: true,
            transport: McpTransport::Stdio,
            agents: vec![],
            url: String::new(),
            headers: vec![],
            command: ok_script.to_string_lossy().into_owned(),
            args: vec![],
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
        let ok_res = check_server(&client, &ok_server, |t| {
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
        std::fs::set_permissions(&fail_script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let fail_server = McpServer {
            command: fail_script.to_string_lossy().into_owned(),
            ..ok_server
        };
        let secrets = fail_server.secret_values();
        let fail_res = check_server(&client, &fail_server, |t| {
            redact_values_and_secrets(t, secrets.iter().map(String::as_str))
        })
        .await;
        assert_eq!(fail_res.state, McpServerCheckState::Failed);
        let err = fail_res.error.0.expect("error");
        assert!(!err.contains("example-std-cccccccc"), "stderr secret leaked: {err}");
        assert!(err.contains("[redacted]"), "{err}");
    }
}
