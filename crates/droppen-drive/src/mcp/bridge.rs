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
//!   (verified to point at an IP-literal loopback `/api/mcp-proxy/...`) and
//!   `DROPPEN_MCP_TOKEN` (`rhm1.*`) are read from the environment, never from
//!   command-line arguments.
//! * The token only ever goes to that loopback address: the HTTP client
//!   ignores `HTTP_PROXY` and friends, which an agent's environment often
//!   carries and which would otherwise receive it in cleartext.
//! * Redirects are disabled (`Policy::none()`), response sizes are capped at
//!   [`MAX_BRIDGE_RESPONSE_BYTES`] (16 MiB), and `stdin` lines are capped at
//!   [`MAX_LINE_BYTES`] (16 MiB).
//! * Any error message emitted on `stdout` scrubs `DROPPEN_MCP_TOKEN` before
//!   serialization so even the loopback token never leaks into model output.
//!
//! # Upstream sessions
//!
//! `initialize` never carries an `Mcp-Session-Id`. When a request carrying one
//! is answered `404`, the upstream session has expired (a restart, an idle
//! timeout): the bridge sends the client's last `initialize` again on its
//! behalf, then `notifications/initialized`, and retries the request once in
//! the new session. The agent behind `stdin` never sees the HTTP session
//! layer. The expired id stays current until a new one replaces it, so a
//! request sent meanwhile meets the same `404` and waits for the recovery
//! rather than going out with no session. A recovery that fails is tried
//! again by the next request to meet the `404`, after a backoff (from
//! `RECOVERY_BACKOFF`, doubling, at most `MAX_RECOVERY_BACKOFF`); a
//! request inside the backoff fails at once, saying when the next try is.
//!
//! # Token renewal
//!
//! The bridge renews its token before it expires, and once more for a call
//! refused because it expired all the same ([`renewal`]).
//!
//! # Errors on `stdout`
//!
//! JSON-RPC error codes the bridge answers with: `-32001` the upstream refused
//! Droppen's stored credentials; `-32002` not found or session expired;
//! `-32003` an upstream or protocol error; `-32004` unreachable or timed out;
//! `-32005` Droppen itself refused the request, its `error` code named (the
//! session's token invalid, expired or revoked; the server disabled, or not
//! for this agent); `-32700` a line that is not JSON, not UTF-8, or too long.

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use serde_json::{json, Value};
use tokio::sync::{mpsc, RwLock, Semaphore};
use tokio::task::JoinSet;

use droppen_base::process_env::{MCP_TOKEN_ENV, MCP_URL_ENV};
use droppen_base::text::clip;

use crate::mcp_io::{is_event_stream, read_bounded_line, StdinLine};

use super::proxy::UPSTREAM_STATUS_HEADER;

mod config;
mod renewal;
mod sse;
use config::CredentialSource;
use renewal::{keep_token_fresh, wall_clock, CLOCK_STEP, RENEW_RETRY};

/// Maximum JSON-RPC line length accepted on `stdin` (16 MiB).
pub const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum HTTP response or cumulative SSE payload accepted per request (16 MiB).
pub const MAX_BRIDGE_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum concurrent in-flight JSON-RPC requests forwarded by one bridge.
/// Responses and notifications from the client never wait for a slot.
const MAX_CONCURRENT_REQUESTS: usize = 32;
/// JSON-RPC id of an `initialize` the bridge sends itself to recover an
/// expired upstream session; its answer is never written to `stdout`.
const REINITIALIZE_ID: &str = "droppen-mcp-bridge-reinitialize";
/// Connect timeout to the local loopback Droppen server.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Per-request response-headers / chunk idle timeout (slightly above the
/// server's 300 s maximum `timeoutSecs` so the proxy's structured timeout wins).
const REQUEST_IDLE_TIMEOUT: Duration = Duration::from_secs(315);
/// How long an `initialize` waits for its answer: an agent starts its MCP
/// servers while it opens a session, and one hanging upstream must not keep
/// the session from opening. Long enough for a hosted command fetched on its
/// first run (`npx`, `uvx`), well inside an agent's two minutes to start, and
/// past the proxy's own wait for one ([`super::host::STDIO_START_TIMEOUT`]),
/// so its answer is what the bridge hears.
const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(90);
/// Best-effort timeout for `DELETE` session teardown on `stdin` EOF: past a
/// hosted process's grace between `SIGTERM` and `SIGKILL`
/// ([`super::host::STOP_GRACE`]), so its stop is usually seen done. It is
/// done either way: the proxy stops it on a task of its own.
const DELETE_SESSION_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum error detail bytes included in synthesized JSON-RPC errors.
const MAX_ERROR_DETAIL_BYTES: usize = 512;
/// The wait after a first failed session recovery; it doubles per failure.
const RECOVERY_BACKOFF: Duration = Duration::from_millis(500);
/// The longest wait between session recovery attempts.
const MAX_RECOVERY_BACKOFF: Duration = Duration::from_secs(30);

const HEADER_MCP_SESSION_ID: &str = "mcp-session-id";
const HEADER_MCP_PROTOCOL_VERSION: &str = "mcp-protocol-version";

/// Validated runtime configuration read from `DROPPEN_MCP_URL` and
/// `DROPPEN_MCP_TOKEN`, or from a private (`0600`) file named by
/// `DROPPEN_MCP_CONFIG` + `DROPPEN_MCP_SERVER`.
#[derive(Clone)]
pub struct BridgeConfig {
    url: String,
    token: String,
    server_name: String,
    source: CredentialSource,
    idle_timeout: Duration,
    recovery_backoff: Duration,
    renew_retry: Duration,
    initialize_timeout: Duration,
    /// The wall clock, Unix milliseconds.
    clock: fn() -> u64,
    /// The longest a wait for a renewal sleeps before it reads `clock` again.
    clock_step: Duration,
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
        if let Some((path, server)) = config::lookup_file_source(&lookup)? {
            let (url, token, _) = config::load_from_file(&path, &server)?;
            let mut cfg = Self::new(url, token, REQUEST_IDLE_TIMEOUT)?;
            cfg.source = CredentialSource::File { path, server };
            return Ok(cfg);
        }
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
        validate_token(&token)?;
        Ok(Self {
            url,
            token,
            server_name,
            source: CredentialSource::Env,
            idle_timeout,
            recovery_backoff: RECOVERY_BACKOFF,
            renew_retry: RENEW_RETRY,
            initialize_timeout: INITIALIZE_TIMEOUT,
            clock: wall_clock,
            clock_step: CLOCK_STEP,
        })
    }

    /// Whether this bridge reads its credentials from a `DROPPEN_MCP_CONFIG`
    /// file (and may reload once on `401 mcp_proxy_token_revoked` after a
    /// startup-lease rebind).
    pub(super) fn file_source(&self) -> Option<(&std::path::Path, &str)> {
        match &self.source {
            CredentialSource::File { path, server } => Some((path.as_path(), server.as_str())),
            CredentialSource::Env => None,
        }
    }
}

/// Verify `token` carries the `rhm1.` prefix and no ASCII control bytes.
pub(super) fn validate_token(token: &str) -> Result<(), String> {
    if !token.starts_with("rhm1.") || token.bytes().any(|b| b.is_ascii_control()) {
        return Err(format!("{MCP_TOKEN_ENV} must be a valid rhm1 capability token"));
    }
    Ok(())
}

/// Verify `raw` is a loopback `http://` URL targeting `/api/mcp-proxy/<id>` and
/// return `<id>` as the server display name.
pub(super) fn validate_loopback_proxy_url(raw: &str) -> Result<String, String> {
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
    // An IP literal: `localhost` would go through the resolver and hosts file.
    let is_loopback = matches!(parsed.host_str(), Some("127.0.0.1" | "[::1]"));
    if !is_loopback {
        return Err(format!("{MCP_URL_ENV} must target loopback as an IP literal (127.0.0.1 or [::1])"));
    }
    let Some(id) = parsed.path().strip_prefix("/api/mcp-proxy/") else {
        return Err(format!("{MCP_URL_ENV} path must target /api/mcp-proxy/{{id}}"));
    };
    if id.is_empty() || id.contains('/') {
        return Err(format!("{MCP_URL_ENV} path must name a single MCP server id"));
    }
    Ok(id.to_string())
}

/// How recovering an expired upstream session went so far.
#[derive(Default)]
struct Recovery {
    /// Failed attempts in a row.
    failures: u32,
    /// After a failure, no attempt before this.
    next_attempt: Option<tokio::time::Instant>,
}

/// Shared runtime state across concurrent requests in one bridge process.
struct BridgeSession<W: Write + Send + 'static> {
    config: BridgeConfig,
    client: reqwest::Client,
    session_id: RwLock<Option<String>>,
    protocol_version: RwLock<Option<String>>,
    /// The client's last `initialize`, sent again to recover an expired session.
    last_initialize: RwLock<Option<Value>>,
    /// Held while one request recovers the session, so others hitting the same
    /// `404` wait for it and use the new session instead of starting their own.
    recovering: tokio::sync::Mutex<Recovery>,
    /// Every token this bridge has held, the one requests carry now last.
    tokens: Mutex<Vec<String>>,
    /// Held while the token is renewed, so the calls its expiry refused meanwhile
    /// wait for that one renewal instead of each asking for its own.
    renewing: tokio::sync::Mutex<()>,
    writer: Mutex<W>,
}

impl<W: Write + Send + 'static> BridgeSession<W> {
    /// The token requests carry now.
    fn token(&self) -> String {
        self.tokens
            .lock()
            .ok()
            .and_then(|tokens| tokens.last().cloned())
            .unwrap_or_else(|| self.config.token.clone())
    }

    /// `text` without any token this bridge has held.
    fn scrub(&self, text: &str) -> String {
        let held = self.tokens.lock().map(|tokens| tokens.clone()).unwrap_or_default();
        let mut text = text.replace(&self.config.token, "[redacted]");
        for token in held.iter().filter(|token| !token.is_empty()) {
            text = text.replace(token.as_str(), "[redacted]");
        }
        text
    }

    fn write_json_line(&self, value: &Value) -> Result<(), String> {
        let serialized = self.scrub(&serde_json::to_string(value).map_err(|e| format!("serialize failed: {e}"))?);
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
            *self.last_initialize.write().await = Some(message.clone());
        }

        let body = match serde_json::to_vec(&message) {
            Ok(bytes) => bytes,
            Err(error) => {
                self.emit_errors(&request_ids, -32603, &format!("failed to encode request: {error}"));
                return;
            }
        };

        // `initialize` opens a session: it never carries the one before.
        let sent_sid = if is_initialize {
            None
        } else {
            self.session_id.read().await.clone()
        };
        let patience = if is_initialize {
            self.config.initialize_timeout.min(self.config.idle_timeout)
        } else {
            self.config.idle_timeout
        };
        let token = self.token();
        let mut response = match self.post_with(&token, &body, sent_sid.as_deref(), patience).await {
            Ok(response) => response,
            Err(message) => {
                self.emit_errors(&request_ids, -32004, &message);
                return;
            }
        };
        // A token the machine slept past, which the bridge did not renew in
        // time: renewed now, and the call made once more with the new one.
        if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            let Some(renewed) = self.retry_after_renewal(response, &token, &body, sent_sid.as_deref(), patience, &request_ids).await else {
                return;
            };
            response = renewed;
        }
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            if let Some(stale) = sent_sid.as_deref() {
                if let Err(message) = self.recover_session(stale).await {
                    self.emit_errors(&request_ids, -32002, &message);
                    return;
                }
                let sid = self.session_id.read().await.clone();
                response = match self.post(&body, sid.as_deref(), patience).await {
                    Ok(response) => response,
                    Err(message) => {
                        self.emit_errors(&request_ids, -32004, &message);
                        return;
                    }
                };
            }
        }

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
            let upstream_status = response
                .headers()
                .get(UPSTREAM_STATUS_HEADER)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<u16>().ok());
            let detail = self.read_error_body(response).await;
            self.handle_http_error(status, upstream_status, &detail, &request_ids);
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
                let safe = self.scrub(&reason);
                self.emit_errors(
                    &request_ids,
                    -32003,
                    &format!("MCP server \"{}\": {safe}", self.config.server_name),
                );
            }
        }
    }

    /// POST `body` to the proxy, in session `sid` when there is one, waiting
    /// `patience` for the answer to begin.
    async fn post(&self, body: &[u8], sid: Option<&str>, patience: Duration) -> Result<reqwest::Response, String> {
        self.post_with(&self.token(), body, sid, patience).await
    }

    /// [`Self::post`] with `token`.
    async fn post_with(&self, token: &str, body: &[u8], sid: Option<&str>, patience: Duration) -> Result<reqwest::Response, String> {
        let mut req = self
            .client
            .post(&self.config.url)
            .header(AUTHORIZATION, format!("Bearer {token}"))
            .header(CONTENT_TYPE, "application/json")
            .header(ACCEPT, "application/json, text/event-stream")
            .body(body.to_vec());
        if let Some(sid) = sid {
            req = req.header(HEADER_MCP_SESSION_ID, sid);
        }
        let ver = self.protocol_version.read().await.clone();
        if let Some(ver) = ver {
            req = req.header(HEADER_MCP_PROTOCOL_VERSION, ver);
        }
        match tokio::time::timeout(patience, req.send()).await {
            Ok(Ok(response)) => Ok(response),
            Ok(Err(error)) => {
                let safe = self.scrub(&error.without_url().to_string());
                Err(format!(
                    "MCP server \"{}\" unreachable: {}",
                    self.config.server_name,
                    clip(&safe, MAX_ERROR_DETAIL_BYTES)
                ))
            }
            Err(_) => Err(format!("MCP server \"{}\" request timed out", self.config.server_name)),
        }
    }

    /// The upstream session `stale` answered `404`: initialize again with the
    /// client's last `initialize` and make the new session current. `stale`
    /// stays current until then, also when the attempt fails, so the next
    /// request to meet the `404` tries again once the backoff is over.
    async fn recover_session(&self, stale: &str) -> Result<(), String> {
        let mut recovery = self.recovering.lock().await;
        if self.session_id.read().await.as_deref() != Some(stale) {
            // Another request recovered while this one waited.
            return Ok(());
        }
        let name = &self.config.server_name;
        let now = tokio::time::Instant::now();
        if let Some(next) = recovery.next_attempt.filter(|next| *next > now) {
            return Err(format!(
                "MCP server \"{name}\" session expired and could not be started again; next attempt in {} ms",
                (next - now).as_millis()
            ));
        }
        match self.reinitialize().await {
            Ok(sid) => {
                *recovery = Recovery::default();
                *self.session_id.write().await = sid.clone();
                let initialized = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
                if let Ok(body) = serde_json::to_vec(&initialized) {
                    let _ = self.post(&body, sid.as_deref(), self.config.idle_timeout).await;
                }
                Ok(())
            }
            Err(reason) => {
                recovery.failures = recovery.failures.saturating_add(1);
                let doublings = recovery.failures.saturating_sub(1).min(16);
                let backoff = self.config.recovery_backoff.saturating_mul(1 << doublings).min(MAX_RECOVERY_BACKOFF);
                recovery.next_attempt = Some(tokio::time::Instant::now() + backoff);
                Err(format!(
                    "MCP server \"{name}\" session expired and starting it again failed ({reason}); next attempt in {} ms",
                    backoff.as_millis()
                ))
            }
        }
    }

    /// Send the client's last `initialize` again, as the bridge's own: the new
    /// session's id (none from a server without sessions) once it is answered.
    async fn reinitialize(&self) -> Result<Option<String>, String> {
        let Some(mut initialize) = self.last_initialize.read().await.clone() else {
            return Err("no initialize from the client to send again".to_string());
        };
        initialize["id"] = json!(REINITIALIZE_ID);
        let body = serde_json::to_vec(&initialize).map_err(|error| format!("cannot encode initialize: {error}"))?;
        let patience = self.config.initialize_timeout.min(self.config.idle_timeout);
        let response = self.post(&body, None, patience).await?;
        if !response.status().is_success() {
            return Err(format!("HTTP {}", response.status().as_u16()));
        }
        let sid = response
            .headers()
            .get(HEADER_MCP_SESSION_ID)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if !self.initialize_answered(response).await {
            return Err("initialize was not answered".to_string());
        }
        Ok(sid)
    }

    /// Whether the answer to the bridge's own `initialize` is a result, read
    /// as JSON or as an event stream, and never written to `stdout`.
    async fn initialize_answered(&self, mut response: reqwest::Response) -> bool {
        let is_answer = |value: &Value| {
            let answers = |item: &Value| item.get("id") == Some(&json!(REINITIALIZE_ID)) && item.get("result").is_some();
            match value {
                Value::Array(items) => items.iter().any(answers),
                item => answers(item),
            }
        };
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        if !is_event_stream(&content_type) {
            return read_bounded_response(response, self.config.idle_timeout, MAX_BRIDGE_RESPONSE_BYTES)
                .await
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .is_some_and(|value| is_answer(&value));
        }
        let mut pending: Vec<u8> = Vec::new();
        let mut data: Vec<String> = Vec::new();
        let mut total = 0usize;
        while let Ok(Ok(Some(chunk))) = tokio::time::timeout(self.config.idle_timeout, response.chunk()).await {
            total = total.saturating_add(chunk.len());
            if total > MAX_BRIDGE_RESPONSE_BYTES {
                return false;
            }
            pending.extend_from_slice(&chunk);
            while let Some(pos) = pending.iter().position(|&b| b == b'\n') {
                let raw: Vec<u8> = pending.drain(..=pos).collect();
                let line = String::from_utf8_lossy(&raw);
                let line = line.trim_end_matches(['\r', '\n']);
                if let Some(rest) = line.strip_prefix("data:") {
                    data.push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
                } else if line.is_empty() && !data.is_empty() {
                    let event = data.join("\n");
                    data.clear();
                    if serde_json::from_str::<Value>(&event).is_ok_and(|value| is_answer(&value)) {
                        return true;
                    }
                }
            }
        }
        false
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

    fn handle_http_error(&self, status: reqwest::StatusCode, upstream_status: Option<u16>, detail: &str, request_ids: &[Value]) {
        if request_ids.is_empty() {
            return;
        }
        // The proxy's own answers carry a stable `error` code.
        let proxy_answer = serde_json::from_str::<Value>(detail).ok();
        let proxy_code = proxy_answer
            .as_ref()
            .and_then(|answer| answer.get("error"))
            .and_then(Value::as_str);
        let name = &self.config.server_name;
        if status == reqwest::StatusCode::BAD_GATEWAY && proxy_code == Some("upstream_auth_failed") {
            let shown = upstream_status.map_or_else(|| "HTTP error".to_string(), |code| format!("HTTP {code}"));
            let said = proxy_answer
                .as_ref()
                .and_then(|answer| answer.get("detail"))
                .and_then(Value::as_str)
                .map(|detail| clip(&self.scrub(detail.trim()), MAX_ERROR_DETAIL_BYTES))
                .filter(|detail| !detail.is_empty());
            let summary = format!("MCP server \"{name}\" refused the credentials Droppen holds for it ({shown})");
            let message = said.map_or_else(|| summary.clone(), |said| format!("{summary}: {said}"));
            self.emit_errors(request_ids, -32001, &message);
            return;
        }
        if matches!(status, reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN) {
            if let Some(code) = proxy_code {
                let mut message = format!("Droppen refused this request for MCP server \"{name}\" ({code})");
                if code == "mcp_proxy_token_expired" {
                    // Past the renewal a refused call gets: the renewed token
                    // refused too, or one that expired since.
                    message.push_str(": its token has expired");
                }
                self.emit_errors(request_ids, -32005, &message);
                return;
            }
        }
        // If the upstream already returned a structured JSON-RPC error object,
        // preserve its code and message (with scrubbed detail) for the caller.
        if request_ids.len() == 1 {
            if let Ok(parsed) = serde_json::from_str::<Value>(detail) {
                if let Some(err_obj) = parsed.get("error").and_then(Value::as_object) {
                    let code = err_obj.get("code").and_then(Value::as_i64).unwrap_or(-32003);
                    let raw_msg = err_obj.get("message").and_then(Value::as_str).unwrap_or("upstream error");
                    let safe_msg = clip(&self.scrub(raw_msg), MAX_ERROR_DETAIL_BYTES);
                    self.emit_errors(request_ids, code, &safe_msg);
                    return;
                }
            }
        }

        let clean_detail = clip(&self.scrub(detail.trim()), MAX_ERROR_DETAIL_BYTES);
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
        match read_bounded_response(response, timeout, 32 * 1024).await {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(_) => String::new(),
        }
    }

    fn emit_errors(&self, request_ids: &[Value], code: i64, message: &str) {
        let safe_message = self.scrub(message);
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
            .header(AUTHORIZATION, format!("Bearer {}", self.token()))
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

async fn read_bounded_response(
    response: reqwest::Response,
    timeout: Duration,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    use crate::mcp_io::{BodyLimit, BoundedBodyError};
    crate::mcp_io::read_bounded_body(response, tokio::time::Instant::now() + timeout, max_bytes, BodyLimit::Reject)
        .await
        .map(|(buf, _)| buf)
        .map_err(|err| match err {
            BoundedBodyError::TooLarge => format!("response exceeded {max_bytes} byte limit"),
            BoundedBodyError::Timeout { .. } => "response timed out".to_string(),
            BoundedBodyError::Transport { error, .. } => format!("connection error: {}", error.without_url()),
        })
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

    serve_lines(rx, std::io::stdout(), config, MAX_CONCURRENT_REQUESTS).await
}

/// The bridge's HTTP client: no redirects, and never a proxy from the
/// environment, since the only address it talks to is the loopback one.
fn bridge_client() -> Result<reqwest::Client, String> {
    droppen_base::outbound::ensure_tls_provider();
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(CONNECT_TIMEOUT)
        .build()
        .map_err(|error| format!("cannot initialize HTTP client: {error}"))
}

/// Whether `message` (or any message of a batch) is a request: it has a
/// `method` and an `id`, so the server answers it. Responses and
/// notifications from the client are not.
fn is_request(message: &Value) -> bool {
    let request = |item: &Value| item.get("method").is_some() && item.get("id").is_some();
    match message {
        Value::Array(items) => items.iter().any(request),
        item => request(item),
    }
}

async fn serve_lines<W: Write + Send + 'static>(
    mut rx: mpsc::Receiver<std::io::Result<StdinLine>>,
    writer: W,
    config: BridgeConfig,
    max_concurrent: usize,
) -> Result<(), String> {
    let client = bridge_client()?;

    let session = Arc::new(BridgeSession {
        config,
        client,
        session_id: RwLock::new(None),
        protocol_version: RwLock::new(None),
        last_initialize: RwLock::new(None),
        recovering: tokio::sync::Mutex::new(Recovery::default()),
        tokens: Mutex::new(Vec::new()),
        renewing: tokio::sync::Mutex::new(()),
        writer: Mutex::new(writer),
    });
    let renewer = tokio::spawn(keep_token_fresh(Arc::clone(&session)));

    let semaphore = Arc::new(Semaphore::new(max_concurrent));
    let mut in_flight: JoinSet<()> = JoinSet::new();
    let mut outcome = Ok(());

    while let Some(item) = rx.recv().await {
        // Reap completed tasks opportunistically so the JoinSet never grows unbounded.
        while in_flight.try_join_next().is_some() {}

        let line = match item {
            Ok(StdinLine::Line(line)) => line,
            Err(error) => {
                // Finish what is in flight and close the session first.
                outcome = Err(format!("stdin read failed: {error}"));
                break;
            }
            Ok(StdinLine::TooLong) => {
                let _ = session.write_json_line(&json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": { "code": -32700, "message": format!("request exceeds {MAX_LINE_BYTES} byte limit") }
                }));
                continue;
            }
            Ok(StdinLine::InvalidUtf8) => {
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
        } else if is_request(&message) {
            let Ok(permit) = Arc::clone(&semaphore).acquire_owned().await else {
                break;
            };
            let session_clone = Arc::clone(&session);
            in_flight.spawn(async move {
                let _permit = permit;
                session_clone.handle_message(message).await;
            });
        } else {
            // A response to a server request, or a notification: the requests
            // holding every slot may be waiting on exactly this.
            let session_clone = Arc::clone(&session);
            in_flight.spawn(async move { session_clone.handle_message(message).await });
        }
    }

    // Drain all in-flight tasks before tearing down the HTTP session.
    while in_flight.join_next().await.is_some() {}
    session.close_session().await;
    renewer.abort();
    outcome
}

#[cfg(test)]
mod tests;
