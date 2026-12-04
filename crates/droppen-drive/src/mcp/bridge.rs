//! Pure-Rust `stdio` ↔ Streamable HTTP MCP bridge (`droppen mcp-bridge`).
//!
//! Launched by ACP agents (especially agents whose `mcpCapabilities.http` is
//! `false`) as a child stdio MCP server. Translates newline-delimited JSON-RPC
//! 2.0 on `stdin`/`stdout` into Streamable HTTP requests to Droppen's loopback
//! proxy (`/api/mcp-proxy/{id}`), authenticated with a scoped `rhm1` token.
//!
//! # Security Properties
//!
//! * Real upstream credentials never enter this process: only `DROPPEN_MCP_URL`
//!   (verified to point at loopback `/api/mcp-proxy/...`) and
//!   `DROPPEN_MCP_TOKEN` (`rhm1.*`) are read from the environment, never from
//!   command-line arguments.
//! * Redirects are disabled (`Policy::none()`), response sizes are capped at
//!   [`MAX_BRIDGE_RESPONSE_BYTES`] (16 MiB), and `stdin` lines are capped at
//!   [`MAX_LINE_BYTES`] (16 MiB).
//! * Any error message emitted on `stdout` scrubs `DROPPEN_MCP_TOKEN` before
//!   serialization so even the loopback token never leaks into model output.

use std::io::{BufRead, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use serde_json::{json, Value};
use tokio::sync::{mpsc, RwLock, Semaphore};
use tokio::task::JoinSet;

use droppen_base::process_env::{MCP_TOKEN_ENV, MCP_URL_ENV};
use droppen_base::text::clip;

/// Maximum JSON-RPC line length accepted on `stdin` (16 MiB).
pub const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum HTTP response or cumulative SSE payload accepted per request (16 MiB).
pub const MAX_BRIDGE_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum concurrent in-flight JSON-RPC requests forwarded by one bridge.
const MAX_CONCURRENT_REQUESTS: usize = 32;
/// Connect timeout to the local loopback Droppen server.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Per-request response-headers / chunk idle timeout (slightly above the
/// server's 300 s maximum `timeoutSecs` so the proxy's structured timeout wins).
const REQUEST_IDLE_TIMEOUT: Duration = Duration::from_secs(315);
/// Best-effort timeout for `DELETE` session teardown on `stdin` EOF.
const DELETE_SESSION_TIMEOUT: Duration = Duration::from_secs(2);
/// Maximum error detail bytes included in synthesized JSON-RPC errors.
const MAX_ERROR_DETAIL_BYTES: usize = 512;

const HEADER_MCP_SESSION_ID: &str = "mcp-session-id";
const HEADER_MCP_PROTOCOL_VERSION: &str = "mcp-protocol-version";

/// Validated runtime configuration read from `DROPPEN_MCP_URL` and
/// `DROPPEN_MCP_TOKEN`.
#[derive(Clone)]
pub struct BridgeConfig {
    url: String,
    token: String,
    server_name: String,
    idle_timeout: Duration,
}

impl std::fmt::Debug for BridgeConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BridgeConfig")
            .field("url", &self.url)
            .field("server_name", &self.server_name)
            .field("token", &"[redacted]")
            .finish()
    }
}

impl BridgeConfig {
    /// Load and validate configuration from the process environment.
    pub fn from_env() -> Result<Self, String> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let raw_url = lookup(MCP_URL_ENV)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("{MCP_URL_ENV} is not set"))?;
        let token = lookup(MCP_TOKEN_ENV)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("{MCP_TOKEN_ENV} is not set"))?;
        Self::new(raw_url, token, REQUEST_IDLE_TIMEOUT)
    }

    /// Validate an explicit `(url, token)` pair (enforces loopback proxy URL
    /// and `rhm1.` token prefix).
    pub(crate) fn new(url: String, token: String, idle_timeout: Duration) -> Result<Self, String> {
        let server_name = validate_loopback_proxy_url(&url)?;
        if !token.starts_with("rhm1.") || token.bytes().any(|b| b.is_ascii_control()) {
            return Err(format!("{MCP_TOKEN_ENV} must be a valid rhm1 capability token"));
        }
        Ok(Self {
            url,
            token,
            server_name,
            idle_timeout,
        })
    }

    fn scrub(&self, text: &str) -> String {
        if self.token.is_empty() {
            text.to_string()
        } else {
            text.replace(&self.token, "[redacted]")
        }
    }
}

/// Verify `raw` is a loopback `http://` URL targeting `/api/mcp-proxy/<id>` and
/// return `<id>` as the server display name.
fn validate_loopback_proxy_url(raw: &str) -> Result<String, String> {
    let parsed = reqwest::Url::parse(raw).map_err(|_| format!("{MCP_URL_ENV} is not a valid URL"))?;
    if parsed.scheme() != "http" {
        return Err(format!("{MCP_URL_ENV} must use http:// loopback URL"));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(format!("{MCP_URL_ENV} must not include userinfo"));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(format!("{MCP_URL_ENV} must not include query or fragment"));
    }
    let is_loopback = matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "[::1]" | "::1"));
    if !is_loopback {
        return Err(format!("{MCP_URL_ENV} must target loopback (127.0.0.1 / ::1 / localhost)"));
    }
    let Some(id) = parsed.path().strip_prefix("/api/mcp-proxy/") else {
        return Err(format!("{MCP_URL_ENV} path must target /api/mcp-proxy/{{id}}"));
    };
    if id.is_empty() || id.contains('/') {
        return Err(format!("{MCP_URL_ENV} path must name a single MCP server id"));
    }
    Ok(id.to_string())
}

/// One framed line read from `stdin`.
enum StdinLine {
    Line(String),
    TooLong,
    InvalidUtf8,
}

/// Read one `\n`-delimited line from `reader` capped at `max_bytes`, draining
/// any overflow bytes up to the next newline so subsequent lines stay aligned.
fn read_bounded_line<R: BufRead>(reader: &mut R, max_bytes: usize) -> std::io::Result<Option<StdinLine>> {
    let mut buf = Vec::new();
    let mut overflow = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if buf.is_empty() && !overflow {
                return Ok(None);
            }
            break;
        }
        let nl_pos = available.iter().position(|&b| b == b'\n');
        let slice = match nl_pos {
            Some(pos) => &available[..pos],
            None => available,
        };
        if !overflow {
            if buf.len().saturating_add(slice.len()) > max_bytes {
                overflow = true;
                buf.clear();
            } else {
                buf.extend_from_slice(slice);
            }
        }
        let consume = match nl_pos {
            Some(pos) => pos + 1,
            None => available.len(),
        };
        reader.consume(consume);
        if nl_pos.is_some() {
            break;
        }
    }
    if overflow {
        return Ok(Some(StdinLine::TooLong));
    }
    if buf.last() == Some(&b'\r') {
        buf.pop();
    }
    match String::from_utf8(buf) {
        Ok(line) => Ok(Some(StdinLine::Line(line))),
        Err(_) => Ok(Some(StdinLine::InvalidUtf8)),
    }
}

/// Shared runtime state across concurrent requests in one bridge process.
struct BridgeSession<W: Write + Send + 'static> {
    config: BridgeConfig,
    client: reqwest::Client,
    session_id: RwLock<Option<String>>,
    protocol_version: RwLock<Option<String>>,
    writer: Mutex<W>,
}

impl<W: Write + Send + 'static> BridgeSession<W> {
    fn write_json_line(&self, value: &Value) -> Result<(), String> {
        let mut serialized = serde_json::to_string(value).map_err(|e| format!("serialize failed: {e}"))?;
        if serialized.contains(&self.config.token) {
            serialized = self.config.scrub(&serialized);
        }
        let mut lock = self.writer.lock().map_err(|_| "stdout mutex poisoned".to_string())?;
        lock.write_all(serialized.as_bytes())
            .and_then(|()| lock.write_all(b"\n"))
            .and_then(|()| lock.flush())
            .map_err(|e| format!("stdout write failed: {e}"))
    }

    /// Forward one parsed JSON-RPC message (object or batch array) to the
    /// loopback proxy and stream any response(s) back to `stdout`.
    async fn handle_message(&self, message: Value) {
        let request_ids = extract_request_ids(&message);
        let is_initialize = message.get("method").and_then(Value::as_str) == Some("initialize");
        if is_initialize {
            if let Some(ver) = message
                .get("params")
                .and_then(|p| p.get("protocolVersion"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                *self.protocol_version.write().await = Some(ver.to_string());
            }
        }

        let body = match serde_json::to_vec(&message) {
            Ok(bytes) => bytes,
            Err(error) => {
                self.emit_errors(&request_ids, -32603, &format!("failed to encode request: {error}"));
                return;
            }
        };

        let mut req = self
            .client
            .post(&self.config.url)
            .header(AUTHORIZATION, format!("Bearer {}", self.config.token))
            .header(CONTENT_TYPE, "application/json")
            .header(ACCEPT, "application/json, text/event-stream")
            .body(body);

        let sid = self.session_id.read().await.clone();
        if let Some(sid) = sid {
            req = req.header(HEADER_MCP_SESSION_ID, sid);
        }
        let ver = self.protocol_version.read().await.clone();
        if let Some(ver) = ver {
            req = req.header(HEADER_MCP_PROTOCOL_VERSION, ver);
        }

        let response = match tokio::time::timeout(self.config.idle_timeout, req.send()).await {
            Ok(Ok(res)) => res,
            Ok(Err(error)) => {
                let safe = self.config.scrub(&error.without_url().to_string());
                self.emit_errors(
                    &request_ids,
                    -32004,
                    &format!("MCP server \"{}\" unreachable: {}", self.config.server_name, clip(&safe, MAX_ERROR_DETAIL_BYTES)),
                );
                return;
            }
            Err(_) => {
                self.emit_errors(
                    &request_ids,
                    -32004,
                    &format!("MCP server \"{}\" request timed out", self.config.server_name),
                );
                return;
            }
        };

        // Capture Mcp-Session-Id before writing any stdout response so the
        // client's next request sees it immediately.
        if let Some(sid) = response
            .headers()
            .get(HEADER_MCP_SESSION_ID)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            *self.session_id.write().await = Some(sid.to_string());
        }

        let status = response.status();
        if status == reqwest::StatusCode::ACCEPTED || status == reqwest::StatusCode::NO_CONTENT {
            return;
        }

        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();

        if !status.is_success() {
            let detail = self.read_error_body(response).await;
            self.handle_http_error(status, &detail, &request_ids);
            return;
        }

        if is_event_stream(&content_type) {
            self.handle_sse_response(response, &request_ids, is_initialize).await;
            return;
        }

        // Standard `application/json` (or default) response.
        match read_bounded_response(response, self.config.idle_timeout, MAX_BRIDGE_RESPONSE_BYTES).await {
            Ok(bytes) => {
                if bytes.is_empty() {
                    if !request_ids.is_empty() {
                        self.emit_errors(
                            &request_ids,
                            -32003,
                            &format!("MCP server \"{}\" returned an empty response body", self.config.server_name),
                        );
                    }
                    return;
                }
                match serde_json::from_slice::<Value>(&bytes) {
                    Ok(value) => {
                        self.capture_protocol_version(&value, is_initialize).await;
                        self.emit_value(value);
                    }
                    Err(error) => {
                        self.emit_errors(
                            &request_ids,
                            -32003,
                            &format!("MCP server \"{}\" returned invalid JSON: {error}", self.config.server_name),
                        );
                    }
                }
            }
            Err(reason) => {
                let safe = self.config.scrub(&reason);
                self.emit_errors(
                    &request_ids,
                    -32003,
                    &format!("MCP server \"{}\": {safe}", self.config.server_name),
                );
            }
        }
    }

    async fn handle_sse_response(
        &self,
        mut response: reqwest::Response,
        request_ids: &[Value],
        is_initialize: bool,
    ) {
        let mut total_bytes: usize = 0;
        let mut line_buf: Vec<u8> = Vec::new();
        let mut event_data: Vec<String> = Vec::new();
        let mut answered_ids: Vec<Value> = Vec::new();

        loop {
            let chunk = match tokio::time::timeout(self.config.idle_timeout, response.chunk()).await {
                Ok(Ok(Some(chunk))) => chunk,
                Ok(Ok(None)) => {
                    if !line_buf.is_empty() {
                        let line = String::from_utf8_lossy(&line_buf).into_owned();
                        self.process_sse_line(&line, &mut event_data, &mut answered_ids, is_initialize).await;
                    }
                    self.flush_sse_event(&mut event_data, &mut answered_ids, is_initialize).await;
                    break;
                }
                Ok(Err(error)) => {
                    let safe = self.config.scrub(&error.without_url().to_string());
                    self.emit_missing_errors(
                        request_ids,
                        &answered_ids,
                        -32003,
                        &format!("MCP server \"{}\" SSE stream error: {safe}", self.config.server_name),
                    );
                    return;
                }
                Err(_) => {
                    self.emit_missing_errors(
                        request_ids,
                        &answered_ids,
                        -32004,
                        &format!("MCP server \"{}\" SSE stream timed out", self.config.server_name),
                    );
                    return;
                }
            };

            total_bytes = total_bytes.saturating_add(chunk.len());
            if total_bytes > MAX_BRIDGE_RESPONSE_BYTES {
                self.emit_missing_errors(
                    request_ids,
                    &answered_ids,
                    -32003,
                    &format!("MCP server \"{}\" SSE stream exceeded size limit", self.config.server_name),
                );
                return;
            }

            line_buf.extend_from_slice(&chunk);
            while let Some(pos) = line_buf.iter().position(|&b| b == b'\n') {
                let mut raw_line: Vec<u8> = line_buf.drain(..=pos).collect();
                raw_line.pop(); // strip '\n'
                if raw_line.last() == Some(&b'\r') {
                    raw_line.pop();
                }
                let line = String::from_utf8_lossy(&raw_line).into_owned();
                self.process_sse_line(&line, &mut event_data, &mut answered_ids, is_initialize).await;
            }
        }

        // If the stream closed cleanly without answering one or more requests,
        // emit a JSON-RPC error so the caller does not hang.
        self.emit_missing_errors(
            request_ids,
            &answered_ids,
            -32003,
            &format!("MCP server \"{}\" closed SSE stream before answering", self.config.server_name),
        );
    }

    async fn process_sse_line(
        &self,
        line: &str,
        event_data: &mut Vec<String>,
        answered_ids: &mut Vec<Value>,
        is_initialize: bool,
    ) {
        if line.is_empty() {
            self.flush_sse_event(event_data, answered_ids, is_initialize).await;
            return;
        }
        if line.starts_with(':') {
            return; // SSE comment / keepalive
        }
        if let Some(rest) = line.strip_prefix("data:") {
            let data = rest.strip_prefix(' ').unwrap_or(rest);
            event_data.push(data.to_string());
        }
    }

    async fn flush_sse_event(
        &self,
        event_data: &mut Vec<String>,
        answered_ids: &mut Vec<Value>,
        is_initialize: bool,
    ) {
        if event_data.is_empty() {
            return;
        }
        let payload = event_data.join("\n");
        event_data.clear();
        let trimmed = payload.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
            self.capture_protocol_version(&value, is_initialize).await;
            collect_answered_ids(&value, answered_ids);
            self.emit_value(value);
        }
    }

    async fn capture_protocol_version(&self, value: &Value, is_initialize: bool) {
        if !is_initialize {
            return;
        }
        if let Some(ver) = value
            .get("result")
            .and_then(|r| r.get("protocolVersion"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            *self.protocol_version.write().await = Some(ver.to_string());
        }
    }

    fn emit_value(&self, value: Value) {
        match value {
            Value::Array(items) => {
                for item in items {
                    let _ = self.write_json_line(&item);
                }
            }
            other => {
                let _ = self.write_json_line(&other);
            }
        }
    }

    fn handle_http_error(&self, status: reqwest::StatusCode, detail: &str, request_ids: &[Value]) {
        if request_ids.is_empty() {
            return;
        }
        // If the upstream already returned a structured JSON-RPC error object,
        // preserve its code and message (with scrubbed detail) for the caller.
        if request_ids.len() == 1 {
            if let Ok(parsed) = serde_json::from_str::<Value>(detail) {
                if let Some(err_obj) = parsed.get("error").and_then(Value::as_object) {
                    let code = err_obj.get("code").and_then(Value::as_i64).unwrap_or(-32003);
                    let raw_msg = err_obj.get("message").and_then(Value::as_str).unwrap_or("upstream error");
                    let safe_msg = clip(&self.config.scrub(raw_msg), MAX_ERROR_DETAIL_BYTES);
                    self.emit_errors(request_ids, code, &safe_msg);
                    return;
                }
            }
        }

        let clean_detail = clip(&self.config.scrub(detail.trim()), MAX_ERROR_DETAIL_BYTES);
        let (code, summary) = match status.as_u16() {
            401 | 403 => (
                -32001,
                format!("MCP server \"{}\" authentication or access failed (HTTP {})", self.config.server_name, status.as_u16()),
            ),
            404 => (
                -32002,
                format!("MCP server \"{}\" not found or session expired (HTTP 404)", self.config.server_name),
            ),
            code_num => (
                -32003,
                format!("MCP server \"{}\" upstream error (HTTP {code_num})", self.config.server_name),
            ),
        };
        let message = if clean_detail.is_empty() {
            summary
        } else {
            format!("{summary}: {clean_detail}")
        };
        self.emit_errors(request_ids, code, &message);
    }

    async fn read_error_body(&self, response: reqwest::Response) -> String {
        let timeout = self.config.idle_timeout.min(Duration::from_secs(5));
        match read_bounded_response(response, timeout, 8 * 1024).await {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(_) => String::new(),
        }
    }

    fn emit_errors(&self, request_ids: &[Value], code: i64, message: &str) {
        let safe_message = self.config.scrub(message);
        for id in request_ids {
            let _ = self.write_json_line(&json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {
                    "code": code,
                    "message": safe_message,
                }
            }));
        }
    }

    fn emit_missing_errors(&self, request_ids: &[Value], answered_ids: &[Value], code: i64, message: &str) {
        let missing: Vec<Value> = request_ids
            .iter()
            .filter(|id| !answered_ids.contains(id))
            .cloned()
            .collect();
        if !missing.is_empty() {
            self.emit_errors(&missing, code, message);
        }
    }

    /// Best-effort `DELETE` to tear down a stateful Streamable HTTP session on
    /// `stdin` EOF.
    async fn close_session(&self) {
        let Some(sid) = self.session_id.read().await.clone() else {
            return;
        };
        let mut req = self
            .client
            .delete(&self.config.url)
            .header(AUTHORIZATION, format!("Bearer {}", self.config.token))
            .header(HEADER_MCP_SESSION_ID, sid);
        let ver = self.protocol_version.read().await.clone();
        if let Some(ver) = ver {
            req = req.header(HEADER_MCP_PROTOCOL_VERSION, ver);
        }
        let _ = tokio::time::timeout(DELETE_SESSION_TIMEOUT, req.send()).await;
    }
}

/// Extract JSON-RPC request `"id"` values (single object or batch array).
/// Notifications (messages without `"id"`) return an empty list.
fn extract_request_ids(message: &Value) -> Vec<Value> {
    match message {
        Value::Object(map) => map.get("id").cloned().into_iter().collect(),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| item.as_object()?.get("id").cloned())
            .collect(),
        _ => Vec::new(),
    }
}

/// Record any JSON-RPC response `"id"` values observed in an SSE event.
fn collect_answered_ids(value: &Value, out: &mut Vec<Value>) {
    match value {
        Value::Object(map) => {
            if (map.contains_key("result") || map.contains_key("error")) && map.contains_key("id") {
                if let Some(id) = map.get("id") {
                    out.push(id.clone());
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_answered_ids(item, out);
            }
        }
        _ => {}
    }
}

fn is_event_stream(content_type: &str) -> bool {
    content_type
        .split(';')
        .next()
        .is_some_and(|media| media.trim().eq_ignore_ascii_case("text/event-stream"))
}

async fn read_bounded_response(
    mut response: reqwest::Response,
    timeout: Duration,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut buf = Vec::new();
    loop {
        let Some(remaining) = deadline.checked_duration_since(tokio::time::Instant::now()) else {
            return Err("response timed out".to_string());
        };
        match tokio::time::timeout(remaining, response.chunk()).await {
            Ok(Ok(Some(chunk))) => {
                if buf.len().saturating_add(chunk.len()) > max_bytes {
                    return Err(format!("response exceeded {max_bytes} byte limit"));
                }
                buf.extend_from_slice(&chunk);
            }
            Ok(Ok(None)) => return Ok(buf),
            Ok(Err(error)) => return Err(format!("connection error: {}", error.without_url())),
            Err(_) => return Err("response timed out".to_string()),
        }
    }
}

/// Run the stdio ↔ Streamable HTTP bridge using `DROPPEN_MCP_URL` and
/// `DROPPEN_MCP_TOKEN`.
pub async fn run() -> Result<(), String> {
    let config = BridgeConfig::from_env()?;
    let (tx, rx) = mpsc::channel::<std::io::Result<StdinLine>>(32);
    // Read stdin on a dedicated OS thread so blocking reads never stall tokio.
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut lock = stdin.lock();
        loop {
            match read_bounded_line(&mut lock, MAX_LINE_BYTES) {
                Ok(None) => break,
                Ok(Some(line)) => {
                    if tx.blocking_send(Ok(line)).is_err() {
                        break;
                    }
                }
                Err(error) => {
                    let _ = tx.blocking_send(Err(error));
                    break;
                }
            }
        }
    });

    serve_lines(rx, std::io::stdout(), config).await
}

async fn serve_lines<W: Write + Send + 'static>(
    mut rx: mpsc::Receiver<std::io::Result<StdinLine>>,
    writer: W,
    config: BridgeConfig,
) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .build()
        .map_err(|error| format!("cannot initialize HTTP client: {error}"))?;

    let session = Arc::new(BridgeSession {
        config,
        client,
        session_id: RwLock::new(None),
        protocol_version: RwLock::new(None),
        writer: Mutex::new(writer),
    });

    let semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_REQUESTS));
    let mut in_flight: JoinSet<()> = JoinSet::new();

    while let Some(item) = rx.recv().await {
        // Reap completed tasks opportunistically so the JoinSet never grows unbounded.
        while in_flight.try_join_next().is_some() {}

        let line = match item.map_err(|error| format!("stdin read failed: {error}"))? {
            StdinLine::Line(line) => line,
            StdinLine::TooLong => {
                let _ = session.write_json_line(&json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": { "code": -32700, "message": format!("request exceeds {MAX_LINE_BYTES} byte limit") }
                }));
                continue;
            }
            StdinLine::InvalidUtf8 => {
                let _ = session.write_json_line(&json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": { "code": -32700, "message": "request is not valid UTF-8" }
                }));
                continue;
            }
        };

        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let message: Value = match serde_json::from_str(trimmed) {
            Ok(val) => val,
            Err(error) => {
                let _ = session.write_json_line(&json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": { "code": -32700, "message": format!("invalid JSON: {error}") }
                }));
                continue;
            }
        };

        // Run `initialize` sequentially before spawning subsequent messages so
        // `Mcp-Session-Id` and `MCP-Protocol-Version` are captured atomically
        // even when a client pipelines `notifications/initialized` right after.
        let is_initialize = message.get("method").and_then(Value::as_str) == Some("initialize");
        if is_initialize {
            session.handle_message(message).await;
        } else {
            let Ok(permit) = Arc::clone(&semaphore).acquire_owned().await else {
                break;
            };
            let session_clone = Arc::clone(&session);
            in_flight.spawn(async move {
                let _permit = permit;
                session_clone.handle_message(message).await;
            });
        }
    }

    // Drain all in-flight tasks before tearing down the HTTP session.
    while in_flight.join_next().await.is_some() {}
    session.close_session().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    use futures_util::stream;
    use gotcha::axum::body::{Body, Bytes};
    use gotcha::axum::http::{HeaderMap, StatusCode};
    use gotcha::axum::response::Response;
    use gotcha::axum::routing::any;
    use gotcha::axum::Router;

    #[derive(Clone, Default)]
    struct SharedBuf(Arc<Mutex<Vec<u8>>>);

    impl Write for SharedBuf {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("lock").extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl SharedBuf {
        fn lines(&self) -> Vec<Value> {
            let text = String::from_utf8(self.0.lock().expect("lock").clone()).expect("utf8");
            text.lines()
                .filter(|l| !l.trim().is_empty())
                .map(|l| serde_json::from_str(l).expect("valid json line"))
                .collect()
        }
    }

    #[test]
    fn config_requires_loopback_proxy_url_and_rhm1_token() {
        assert!(BridgeConfig::new(
            "http://127.0.0.1:4800/api/mcp-proxy/example-memory".into(),
            "rhm1.abc.def".into(),
            Duration::from_secs(5),
        )
        .is_ok());

        // Rejects non-loopback host, https, query string, wrong path, and non-rhm1 token.
        assert!(BridgeConfig::new(
            "http://example.com/api/mcp-proxy/example-memory".into(),
            "rhm1.abc.def".into(),
            Duration::from_secs(5),
        )
        .is_err());
        assert!(BridgeConfig::new(
            "https://127.0.0.1:4800/api/mcp-proxy/example-memory".into(),
            "rhm1.abc.def".into(),
            Duration::from_secs(5),
        )
        .is_err());
        assert!(BridgeConfig::new(
            "http://127.0.0.1:4800/api/mcp-proxy/example-memory?x=1".into(),
            "rhm1.abc.def".into(),
            Duration::from_secs(5),
        )
        .is_err());
        assert!(BridgeConfig::new(
            "http://127.0.0.1:4800/api/mcp-servers/example-memory".into(),
            "rhm1.abc.def".into(),
            Duration::from_secs(5),
        )
        .is_err());
        assert!(BridgeConfig::new(
            "http://127.0.0.1:4800/api/mcp-proxy/example-memory".into(),
            "rha1.abc.def".into(),
            Duration::from_secs(5),
        )
        .is_err());
    }

    #[tokio::test]
    async fn bridge_handles_stateful_session_sse_202_concurrency_and_delete_on_eof() {
        let deleted = Arc::new(AtomicBool::new(false));
        let deleted_clone = Arc::clone(&deleted);

        let stub = Router::new().route(
            "/api/mcp-proxy/example-memory",
            any(move |method: gotcha::axum::http::Method, headers: HeaderMap, body: Bytes| {
                let deleted = Arc::clone(&deleted_clone);
                async move {
                    assert_eq!(
                        headers.get("authorization").and_then(|v| v.to_str().ok()),
                        Some("Bearer rhm1.stub-token")
                    );
                    if method == gotcha::axum::http::Method::DELETE {
                        assert_eq!(headers.get("mcp-session-id").and_then(|v| v.to_str().ok()), Some("sid-42"));
                        deleted.store(true, Ordering::SeqCst);
                        return Response::builder().status(StatusCode::NO_CONTENT).body(Body::empty()).unwrap();
                    }
                    let req: Value = serde_json::from_slice(&body).expect("json body");
                    match req.get("method").and_then(Value::as_str).unwrap_or("") {
                        "initialize" => Response::builder()
                            .status(StatusCode::OK)
                            .header("content-type", "application/json")
                            .header("mcp-session-id", "sid-42")
                            .body(Body::from(
                                r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26","serverInfo":{"name":"stub"}}}"#,
                            ))
                            .unwrap(),
                        "notifications/initialized" => {
                            assert_eq!(headers.get("mcp-session-id").and_then(|v| v.to_str().ok()), Some("sid-42"));
                            Response::builder().status(StatusCode::ACCEPTED).body(Body::empty()).unwrap()
                        }
                        "tools/call" => {
                            assert_eq!(headers.get("mcp-session-id").and_then(|v| v.to_str().ok()), Some("sid-42"));
                            let id = req.get("id").cloned().unwrap_or(Value::Null);
                            let name = req["params"]["name"].as_str().unwrap_or("");
                            if name == "slow_sse" {
                                tokio::time::sleep(Duration::from_millis(80)).await;
                                let events = vec![
                                    Ok::<Bytes, std::io::Error>(Bytes::from(
                                        "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{\"progress\":50}}\n\n",
                                    )),
                                    Ok::<Bytes, std::io::Error>(Bytes::from(format!(
                                        "data: {{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"ok\":\"sse\"}}}}\n\n"
                                    ))),
                                ];
                                Response::builder()
                                    .status(StatusCode::OK)
                                    .header("content-type", "text/event-stream")
                                    .body(Body::from_stream(stream::iter(events)))
                                    .unwrap()
                            } else {
                                Response::builder()
                                    .status(StatusCode::OK)
                                    .header("content-type", "application/json")
                                    .body(Body::from(format!(
                                        "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"ok\":\"fast\"}}}}"
                                    )))
                                    .unwrap()
                            }
                        }
                        _ => Response::builder().status(StatusCode::NOT_FOUND).body(Body::empty()).unwrap(),
                    }
                }
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            let _ = gotcha::axum::serve(listener, stub).await;
        });

        let (tx, rx) = mpsc::channel(16);
        let inputs = [
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"slow_sse"}}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"fast_json"}}"#,
        ];
        for line in inputs {
            tx.send(Ok(StdinLine::Line(line.to_string()))).await.expect("send");
        }
        drop(tx);

        let out = SharedBuf::default();
        let config = BridgeConfig::new(
            format!("http://{addr}/api/mcp-proxy/example-memory"),
            "rhm1.stub-token".into(),
            Duration::from_secs(5),
        )
        .expect("config");
        serve_lines(rx, out.clone(), config).await.expect("bridge ok");

        assert!(deleted.load(Ordering::SeqCst), "DELETE teardown must be sent on stdin EOF");
        let lines = out.lines();
        // initialize (id 1) + fast_json (id 3) + progress notif + slow_sse (id 2); 202 notification emits nothing.
        assert_eq!(lines.len(), 4, "got lines: {lines:?}");
        assert_eq!(lines[0]["id"], 1);
        // Because slow_sse sleeps 80ms while fast_json responds immediately, id 3 completes before id 2!
        let pos_fast = lines.iter().position(|v| v["id"] == 3).expect("fast response");
        let pos_slow = lines.iter().position(|v| v["id"] == 2).expect("slow response");
        assert!(pos_fast < pos_slow, "concurrent dispatch lets fast call finish before slow SSE call: {lines:?}");
        assert!(lines.iter().any(|v| v["method"] == "notifications/progress"));
    }

    #[tokio::test]
    async fn bridge_maps_401_to_jsonrpc_error_and_scrubs_bridge_token() {
        let stub = Router::new().route(
            "/api/mcp-proxy/example-memory",
            any(|| async {
                (
                    StatusCode::UNAUTHORIZED,
                    "rejected token rhm1.secret-bridge-token",
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            let _ = gotcha::axum::serve(listener, stub).await;
        });

        let (tx, rx) = mpsc::channel(4);
        tx.send(Ok(StdinLine::Line(r#"{"jsonrpc":"2.0","id":7,"method":"tools/list"}"#.into())))
            .await
            .unwrap();
        drop(tx);

        let out = SharedBuf::default();
        let config = BridgeConfig::new(
            format!("http://{addr}/api/mcp-proxy/example-memory"),
            "rhm1.secret-bridge-token".into(),
            Duration::from_secs(5),
        )
        .expect("config");
        serve_lines(rx, out.clone(), config).await.expect("bridge ok");

        let lines = out.lines();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["id"], 7);
        assert_eq!(lines[0]["error"]["code"], -32001);
        let msg = lines[0]["error"]["message"].as_str().unwrap_or("");
        assert!(!msg.contains("rhm1.secret-bridge-token"), "bridge token must be scrubbed: {msg}");
        assert!(msg.contains("HTTP 401"), "status code must be surfaced: {msg}");
    }
}
