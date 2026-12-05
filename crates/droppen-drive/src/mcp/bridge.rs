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
//! An `rhm1` token lives 24 hours and a session can live longer. Once half
//! of its token's lifetime is gone by the wall clock, the bridge trades it on
//! `POST <url>/token` for a new one with the same scope and uses that from
//! then on. It sleeps a minute at most at a time and looks at the clock
//! again, so a machine that slept through the time is noticed as it wakes.
//! A failed trade is tried again after a backoff (30 s, doubling, at most
//! 10 min); a refused one (the process ended, the server gone, the token
//! expired) is not. A call refused because its token expired all the same
//! (the machine slept past the renewal, and the bridge has not looked at the
//! clock since it woke) renews the token at once, one renewal for all the
//! calls refused meanwhile, and is made once more with the new one, only
//! once. Droppen renews a token up to [`RENEWAL_GRACE`] past its expiry; one
//! older than that is replaced by Droppen, which starts the session's agent
//! anew before its next turn. A call whose renewal did not help says why: too
//! old (the next turn starts it anew), revoked, refused otherwise, or failed
//! (the next call tries again). The background renewal says so on stderr
//! too, without the token. Every token it has held is scrubbed from what it
//! writes.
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

use super::lease::RENEWAL_GRACE;
use super::proxy::UPSTREAM_STATUS_HEADER;
use super::token::{token_lifetime, MCP_PROXY_TOKEN_SUFFIX};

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
/// The wait after a first failed token renewal; it doubles per failure.
const RENEW_RETRY: Duration = Duration::from_secs(30);
/// The longest wait between token renewal attempts.
const MAX_RENEW_RETRY: Duration = Duration::from_secs(600);
/// The longest the bridge sleeps before it looks at the wall clock again.
const CLOCK_STEP: Duration = Duration::from_secs(60);
/// How long one token renewal may take.
const RENEW_TIMEOUT: Duration = Duration::from_secs(30);
/// The most of a renewal's answer read.
const MAX_RENEW_RESPONSE_BYTES: usize = 64 * 1024;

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
            recovery_backoff: RECOVERY_BACKOFF,
            renew_retry: RENEW_RETRY,
            initialize_timeout: INITIALIZE_TIMEOUT,
            clock: wall_clock,
            clock_step: CLOCK_STEP,
        })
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

/// Why a token renewal gave no new token.
#[derive(Debug)]
struct RenewalFailure {
    /// Refused, rather than failed: asking again gets the same answer.
    refused: bool,
    /// Droppen's `error` code, when it gave one.
    code: Option<String>,
    /// The status and code, or what went wrong.
    reason: String,
}

impl RenewalFailure {
    /// What a call refused for its expired token says after this.
    fn hint(&self) -> String {
        match self.code.as_deref() {
            Some("mcp_proxy_token_expired") if self.refused => format!(
                "its token expired more than {} hours ago, too long ago to be renewed; the session's next turn starts it anew with a new one",
                RENEWAL_GRACE.as_secs() / 3600
            ),
            Some("mcp_proxy_token_revoked") if self.refused => "its token has expired and cannot be renewed: Droppen revoked it, as it does once \
                 the session ends or the server is removed or added again"
                .to_string(),
            _ if self.refused => format!("its token has expired, and renewing it was refused ({})", self.reason),
            _ => format!("its token has expired, and renewing it failed ({}); the next call tries again", self.reason),
        }
    }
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
            let detail = self.read_error_body(response).await;
            if !refuses_as_expired(&detail) {
                self.handle_http_error(reqwest::StatusCode::UNAUTHORIZED, None, &detail, &request_ids);
                return;
            }
            if let Err(failure) = self.renew(&token).await {
                let message = format!(
                    "Droppen refused this request for MCP server \"{}\" (mcp_proxy_token_expired): {}",
                    self.config.server_name,
                    failure.hint()
                );
                self.emit_errors(&request_ids, -32005, &message);
                return;
            }
            response = match self.post(&body, sent_sid.as_deref(), patience).await {
                Ok(response) => response,
                Err(message) => {
                    self.emit_errors(&request_ids, -32004, &message);
                    return;
                }
            };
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

    /// Renew the token `held`, unless a renewal replaced it already: one
    /// renewal at a time, and the calls that wait for it take its token.
    async fn renew(&self, held: &str) -> Result<(), RenewalFailure> {
        let _renewing = self.renewing.lock().await;
        if self.token() != held {
            return Ok(());
        }
        self.renew_token().await
    }

    /// Trade the current token for a new one at `<url>/token`.
    async fn renew_token(&self) -> Result<(), RenewalFailure> {
        let failed = |reason: String| RenewalFailure {
            refused: false,
            code: None,
            reason,
        };
        let url = format!("{}{MCP_PROXY_TOKEN_SUFFIX}", self.config.url);
        let request = self.client.post(&url).header(AUTHORIZATION, format!("Bearer {}", self.token())).send();
        let response = match tokio::time::timeout(RENEW_TIMEOUT, request).await {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => {
                let safe = self.scrub(&error.without_url().to_string());
                return Err(failed(format!("unreachable: {}", clip(&safe, MAX_ERROR_DETAIL_BYTES))));
            }
            Err(_) => return Err(failed("timed out".to_string())),
        };
        let status = response.status();
        let body = read_bounded_response(response, RENEW_TIMEOUT, MAX_RENEW_RESPONSE_BYTES)
            .await
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        let field = |name: &str| body.as_ref().and_then(|body| body.get(name)).and_then(Value::as_str).map(str::to_string);
        if status.is_success() {
            let Some(token) = field("token").filter(|token| token.starts_with("rhm1.") && !token.bytes().any(|b| b.is_ascii_control())) else {
                return Err(failed("the answer holds no token".to_string()));
            };
            if let Ok(mut tokens) = self.tokens.lock() {
                tokens.push(token);
            }
            return Ok(());
        }
        let code = field("error");
        let reason = code
            .as_deref()
            .map_or_else(|| format!("HTTP {}", status.as_u16()), |code| format!("HTTP {} {code}", status.as_u16()));
        Err(RenewalFailure {
            refused: status.is_client_error() && status != reqwest::StatusCode::TOO_MANY_REQUESTS,
            code,
            reason,
        })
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
                    let safe = self.scrub(&error.without_url().to_string());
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
/// Whether `detail`, what a `401` said, is the proxy refusing an expired token.
fn refuses_as_expired(detail: &str) -> bool {
    serde_json::from_str::<Value>(detail).is_ok_and(|answer| answer.get("error").and_then(Value::as_str) == Some("mcp_proxy_token_expired"))
}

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

    serve_lines(rx, std::io::stdout(), config, MAX_CONCURRENT_REQUESTS).await
}

/// The wall clock, Unix milliseconds.
fn wall_clock() -> u64 {
    u64::try_from(droppen_base::time::now_ms()).unwrap_or(0)
}

/// Renew `session`'s token whenever half its lifetime is gone by the wall
/// clock, until a renewal is refused. A token whose lifetime cannot be read
/// is never renewed.
async fn keep_token_fresh<W: Write + Send + 'static>(session: Arc<BridgeSession<W>>) {
    let mut failures: u32 = 0;
    loop {
        let held = session.token();
        let Some((issued, expires)) = token_lifetime(&held) else {
            return;
        };
        let renew_at = issued.saturating_add((expires - issued) / 2);
        // A sleep does not count the time the machine slept; the clock does.
        loop {
            let now = (session.config.clock)();
            if now >= renew_at {
                break;
            }
            tokio::time::sleep(Duration::from_millis(renew_at - now).min(session.config.clock_step)).await;
        }
        match session.renew(&held).await {
            Ok(()) => failures = 0,
            Err(failure) => {
                let name = &session.config.server_name;
                let next = if failure.refused { "not trying again" } else { "trying again" };
                eprintln!(
                    "droppen mcp-bridge: MCP server \"{name}\": renewing the proxy token failed ({}); {next}",
                    failure.reason
                );
                if failure.refused {
                    return;
                }
                failures = failures.saturating_add(1);
                let doublings = (failures - 1).min(16);
                tokio::time::sleep(session.config.renew_retry.saturating_mul(1 << doublings).min(MAX_RENEW_RETRY)).await;
            }
        }
    }
}

/// The bridge's HTTP client: no redirects, and never a proxy from the
/// environment, since the only address it talks to is the loopback one.
fn bridge_client() -> Result<reqwest::Client, String> {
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
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    use futures_util::stream;
    use gotcha::axum::body::{Body, Bytes};
    use gotcha::axum::http::{HeaderMap, StatusCode};
    use gotcha::axum::response::Response;
    use gotcha::axum::routing::any;
    use gotcha::axum::Router;

    /// r1 M2, L4 of the hosted servers: the bridge waits past a hosted
    /// process's grace when it closes its session, and past the proxy's own
    /// wait for a hosted process to start, so the proxy's answer is the one
    /// it hears.
    #[test]
    fn the_bridge_waits_past_what_the_proxy_waits_for_a_hosted_process() {
        assert!(DELETE_SESSION_TIMEOUT >= super::super::host::STOP_GRACE + Duration::from_secs(2));
        assert!(INITIALIZE_TIMEOUT >= super::super::host::STDIO_START_TIMEOUT + Duration::from_secs(5));
    }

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

        // Loopback only as an IP literal: `localhost` goes through the resolver.
        assert!(BridgeConfig::new(
            "http://[::1]:4800/api/mcp-proxy/example-memory".into(),
            "rhm1.abc.def".into(),
            Duration::from_secs(5),
        )
        .is_ok());
        assert!(BridgeConfig::new(
            "http://localhost:4800/api/mcp-proxy/example-memory".into(),
            "rhm1.abc.def".into(),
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
        serve_lines(rx, out.clone(), config, MAX_CONCURRENT_REQUESTS).await.expect("bridge ok");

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

    async fn spawn(router: Router) -> std::net::SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            let _ = gotcha::axum::serve(listener, router).await;
        });
        addr
    }

    fn config_for(addr: std::net::SocketAddr, token: &str) -> BridgeConfig {
        BridgeConfig::new(format!("http://{addr}/api/mcp-proxy/example-memory"), token.into(), Duration::from_secs(5))
            .expect("config")
    }

    async fn run_lines(lines: Vec<StdinLine>, config: BridgeConfig, max_concurrent: usize) -> (Result<(), String>, Vec<Value>) {
        let (tx, rx) = mpsc::channel(16);
        for line in lines {
            tx.send(Ok(line)).await.expect("send");
        }
        drop(tx);
        let out = SharedBuf::default();
        let result = tokio::time::timeout(Duration::from_secs(20), serve_lines(rx, out.clone(), config, max_concurrent))
            .await
            .expect("the bridge finishes");
        (result, out.lines())
    }

    fn line(text: &str) -> StdinLine {
        StdinLine::Line(text.to_string())
    }

    /// The proxy's own refusals and an upstream refusing Droppen's stored
    /// credentials come out as different JSON-RPC errors; the bridge token is
    /// scrubbed from both.
    #[tokio::test]
    async fn proxy_refusals_and_upstream_auth_failures_map_to_their_own_errors() {
        let stub = Router::new()
            .route(
                "/api/mcp-proxy/example-memory",
                any(|body: Bytes| async move {
                    let req: Value = serde_json::from_slice(&body).expect("json");
                    match req["id"].as_i64() {
                        Some(7) => Response::builder()
                            .status(StatusCode::UNAUTHORIZED)
                            .header("content-type", "application/json")
                            .body(Body::from(r#"{"error":"mcp_proxy_token_expired","hint":"rhm1.secret-bridge-token"}"#))
                            .unwrap(),
                        _ => Response::builder()
                            .status(StatusCode::BAD_GATEWAY)
                            .header("content-type", "application/json")
                            .header(UPSTREAM_STATUS_HEADER, "403")
                            .body(Body::from(
                                r#"{"error":"upstream_auth_failed","hint":"refused","detail":"no access for [redacted] via rhm1.secret-bridge-token"}"#,
                            ))
                            .unwrap(),
                    }
                }),
            );
        let addr = spawn(stub).await;
        let (result, lines) = run_lines(
            vec![
                line(r#"{"jsonrpc":"2.0","id":7,"method":"tools/list"}"#),
                line(r#"{"jsonrpc":"2.0","id":8,"method":"tools/list"}"#),
            ],
            config_for(addr, "rhm1.secret-bridge-token"),
            MAX_CONCURRENT_REQUESTS,
        )
        .await;
        result.expect("bridge ok");
        assert_eq!(lines.len(), 2, "{lines:?}");
        let by_id = |id: i64| lines.iter().find(|v| v["id"] == id).expect("answered");
        assert_eq!(by_id(7)["error"]["code"], -32005);
        assert!(by_id(7)["error"]["message"].as_str().unwrap_or("").contains("mcp_proxy_token_expired"));
        assert_eq!(by_id(8)["error"]["code"], -32001);
        let upstream = by_id(8)["error"]["message"].as_str().unwrap_or("").to_string();
        assert!(upstream.contains("HTTP 403") && upstream.contains("[redacted]"), "{upstream}");
        for value in &lines {
            assert!(!value.to_string().contains("rhm1.secret-bridge-token"), "bridge token must be scrubbed: {value}");
        }
    }

    /// M2: `initialize` never carries a session id; a `404` on a request that
    /// did makes the bridge initialize again, quietly, and retry once.
    #[tokio::test]
    async fn an_expired_upstream_session_is_initialized_again_and_the_request_retried() {
        let seen: Arc<Mutex<Vec<(String, Option<String>)>>> = Arc::default();
        let initializes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let stub = Router::new().route(
            "/api/mcp-proxy/example-memory",
            any({
                let seen = Arc::clone(&seen);
                let initializes = Arc::clone(&initializes);
                move |method: gotcha::axum::http::Method, headers: HeaderMap, body: Bytes| {
                    let seen = Arc::clone(&seen);
                    let initializes = Arc::clone(&initializes);
                    async move {
                        let sid = headers.get("mcp-session-id").and_then(|v| v.to_str().ok()).map(str::to_string);
                        if method == gotcha::axum::http::Method::DELETE {
                            seen.lock().unwrap().push(("DELETE".into(), sid));
                            return Response::builder().status(StatusCode::NO_CONTENT).body(Body::empty()).unwrap();
                        }
                        let req: Value = serde_json::from_slice(&body).expect("json");
                        let name = req["method"].as_str().unwrap_or("").to_string();
                        seen.lock().unwrap().push((name.clone(), sid.clone()));
                        match name.as_str() {
                            "initialize" => {
                                let n = initializes.fetch_add(1, Ordering::SeqCst) + 1;
                                let reply = format!(
                                    "data: {{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":{{\"protocolVersion\":\"2025-03-26\"}}}}\n\n",
                                    req["id"]
                                );
                                Response::builder()
                                    .status(StatusCode::OK)
                                    .header("content-type", "text/event-stream")
                                    .header("mcp-session-id", format!("sid-{n}"))
                                    .body(Body::from(reply))
                                    .unwrap()
                            }
                            "notifications/initialized" => Response::builder().status(StatusCode::ACCEPTED).body(Body::empty()).unwrap(),
                            _ if sid.as_deref() == Some("sid-1") => {
                                // The upstream restarted: the first session is gone.
                                Response::builder().status(StatusCode::NOT_FOUND).body(Body::empty()).unwrap()
                            }
                            _ => Response::builder()
                                .status(StatusCode::OK)
                                .header("content-type", "application/json")
                                .body(Body::from(format!(r#"{{"jsonrpc":"2.0","id":{},"result":{{"ok":true}}}}"#, req["id"])))
                                .unwrap(),
                        }
                    }
                }
            }),
        );
        let addr = spawn(stub).await;
        let (result, lines) = run_lines(
            vec![
                line(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#),
                line(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#),
            ],
            config_for(addr, "rhm1.stub-token"),
            MAX_CONCURRENT_REQUESTS,
        )
        .await;
        result.expect("bridge ok");

        assert_eq!(lines.len(), 2, "only the client's own answers reach stdout: {lines:?}");
        assert_eq!(lines[0]["id"], 1);
        assert_eq!(lines[1]["id"], 2);
        assert_eq!(lines[1]["result"]["ok"], true);

        let seen = seen.lock().unwrap().clone();
        let expected: Vec<(String, Option<String>)> = [
            ("initialize", None),
            ("tools/list", Some("sid-1")),
            ("initialize", None),
            ("notifications/initialized", Some("sid-2")),
            ("tools/list", Some("sid-2")),
            ("DELETE", Some("sid-2")),
        ]
        .into_iter()
        .map(|(name, sid)| (name.to_string(), sid.map(str::to_string)))
        .collect();
        assert_eq!(seen, expected);
    }

    /// r2 N1/N2: a failed recovery keeps the expired session current, so the
    /// next request to meet its `404` tries again once the backoff is over; a
    /// request inside the backoff fails at once without an `initialize`; and a
    /// request sent while a recovery runs carries the old id and waits for it,
    /// never going out with no session.
    #[tokio::test]
    async fn a_failed_recovery_is_tried_again_after_a_backoff_and_no_request_goes_out_sessionless() {
        let seen: Arc<Mutex<Vec<(String, Option<String>)>>> = Arc::default();
        let initializes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let stub = Router::new().route(
            "/api/mcp-proxy/example-memory",
            any({
                let seen = Arc::clone(&seen);
                let initializes = Arc::clone(&initializes);
                move |method: gotcha::axum::http::Method, headers: HeaderMap, body: Bytes| {
                    let seen = Arc::clone(&seen);
                    let initializes = Arc::clone(&initializes);
                    async move {
                        let sid = headers.get("mcp-session-id").and_then(|v| v.to_str().ok()).map(str::to_string);
                        if method == gotcha::axum::http::Method::DELETE {
                            seen.lock().unwrap().push(("DELETE".into(), sid));
                            return Response::builder().status(StatusCode::NO_CONTENT).body(Body::empty()).unwrap();
                        }
                        let req: Value = serde_json::from_slice(&body).expect("json");
                        let name = req["method"].as_str().unwrap_or("").to_string();
                        seen.lock().unwrap().push((name.clone(), sid.clone()));
                        let answer = |sid: Option<&str>| {
                            let mut builder = Response::builder().status(StatusCode::OK).header("content-type", "application/json");
                            if let Some(sid) = sid {
                                builder = builder.header("mcp-session-id", sid);
                            }
                            builder
                                .body(Body::from(format!(r#"{{"jsonrpc":"2.0","id":{},"result":{{"ok":true}}}}"#, req["id"])))
                                .unwrap()
                        };
                        match name.as_str() {
                            "initialize" => match initializes.fetch_add(1, Ordering::SeqCst) + 1 {
                                1 => answer(Some("sid-1")),
                                // The upstream is still coming back.
                                2 => Response::builder().status(StatusCode::SERVICE_UNAVAILABLE).body(Body::empty()).unwrap(),
                                _ => {
                                    tokio::time::sleep(Duration::from_millis(400)).await;
                                    answer(Some("sid-2"))
                                }
                            },
                            "notifications/initialized" => Response::builder().status(StatusCode::ACCEPTED).body(Body::empty()).unwrap(),
                            _ => match sid.as_deref() {
                                Some("sid-2") => answer(None),
                                Some(_) => Response::builder().status(StatusCode::NOT_FOUND).body(Body::empty()).unwrap(),
                                None => Response::builder().status(StatusCode::BAD_REQUEST).body(Body::empty()).unwrap(),
                            },
                        }
                    }
                }
            }),
        );
        let addr = spawn(stub).await;
        let mut config = config_for(addr, "rhm1.stub-token");
        config.recovery_backoff = Duration::from_millis(1500);
        let (tx, rx) = mpsc::channel(16);
        let out = SharedBuf::default();
        let bridge = tokio::spawn(serve_lines(rx, out.clone(), config, MAX_CONCURRENT_REQUESTS));
        let answer = |id: i64| {
            let out = out.clone();
            async move {
                tokio::time::timeout(Duration::from_secs(10), async {
                    loop {
                        if let Some(line) = out.lines().into_iter().find(|v| v["id"] == id) {
                            return line;
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await
                .expect("answered")
            }
        };
        let send = |text: String| {
            let tx = tx.clone();
            async move { tx.send(Ok(line(&text))).await.expect("send") }
        };
        let request = |id: i64| format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/list"}}"#);

        send(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#.into()).await;
        assert_eq!(answer(1).await["result"]["ok"], true);

        // The session expired and the first recovery fails: a clear error.
        send(request(2)).await;
        let failed = answer(2).await;
        assert_eq!(failed["error"]["code"], -32002, "{failed}");
        assert!(failed["error"]["message"].as_str().unwrap_or("").contains("HTTP 503"), "{failed}");
        // Inside the backoff: no new attempt, the error says when.
        send(request(3)).await;
        let waiting = answer(3).await;
        assert!(waiting["error"]["message"].as_str().unwrap_or("").contains("next attempt in"), "{waiting}");
        assert_eq!(initializes.load(Ordering::SeqCst), 2, "no initialize inside the backoff");

        // After it: the next request recovers; one sent meanwhile waits for it.
        tokio::time::sleep(Duration::from_millis(1600)).await;
        send(request(4)).await;
        tokio::time::sleep(Duration::from_millis(150)).await;
        send(request(5)).await;
        assert_eq!(answer(4).await["result"]["ok"], true);
        assert_eq!(answer(5).await["result"]["ok"], true);
        assert_eq!(initializes.load(Ordering::SeqCst), 3, "one recovery for both");

        drop(tx);
        tokio::time::timeout(Duration::from_secs(10), bridge).await.expect("ends").expect("joins").expect("bridge ok");
        let seen = seen.lock().unwrap().clone();
        for (name, sid) in &seen {
            assert!(name == "initialize" || sid.is_some(), "{name} went out with no session: {seen:?}");
        }
        assert_eq!(seen.last(), Some(&("DELETE".to_string(), Some("sid-2".to_string()))), "{seen:?}");
    }

    /// A token for `example-memory` issued `age_ms` ago that lives `ttl_ms`.
    fn proxy_token(age_ms: u64, ttl_ms: u64) -> String {
        let now = u64::try_from(droppen_base::time::now_ms()).expect("now");
        let scope = crate::mcp::TokenScope {
            source: droppen_sessions::Source::Acp,
            session_id: "sess-1",
            agent_id: "example-agent",
            server_id: "example-memory",
            generation: "gen-1",
            nonce: "nonce-1",
        };
        crate::mcp::mint_proxy_token_with_secret_at(b"test-secret-aaaaaaaaaaaaaaaaaaaa", "default", scope, now - age_ms, Duration::from_millis(ttl_ms))
            .expect("mint")
    }

    /// A bridge reading lines from the returned sender, writing to the
    /// returned buffer.
    fn start_bridge(config: BridgeConfig) -> (mpsc::Sender<std::io::Result<StdinLine>>, SharedBuf, tokio::task::JoinHandle<Result<(), String>>) {
        let (tx, rx) = mpsc::channel(16);
        let out = SharedBuf::default();
        let bridge = tokio::spawn(serve_lines(rx, out.clone(), config, MAX_CONCURRENT_REQUESTS));
        (tx, out, bridge)
    }

    async fn answer_to(out: &SharedBuf, id: i64) -> Value {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(line) = out.lines().into_iter().find(|v| v["id"] == id) {
                    return line;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("answered")
    }

    async fn until(what: &str, check: impl Fn() -> bool) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while !check() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{what}"));
    }

    /// Renewal: once three quarters of its token's lifetime are gone, the
    /// bridge trades it for a new one and carries that from then on; neither
    /// token reaches stdout.
    #[tokio::test]
    async fn the_token_is_renewed_before_it_expires_and_carried_from_then_on() {
        // Three quarters gone already; a minute left on the new one.
        let first = proxy_token(3_000, 4_000);
        let second = proxy_token(0, 60_000);
        let bearers: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
        let bearer = |headers: &HeaderMap| {
            headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("").trim_start_matches("Bearer ").to_string()
        };
        let stub = Router::new()
            .route(
                "/api/mcp-proxy/example-memory/token",
                any({
                    let bearers = Arc::clone(&bearers);
                    let second = second.clone();
                    move |headers: HeaderMap| {
                        bearers.lock().unwrap().push(("renew".into(), bearer(&headers)));
                        let second = second.clone();
                        async move {
                            Response::builder()
                                .status(StatusCode::OK)
                                .header("content-type", "application/json")
                                .body(Body::from(json!({ "token": second, "expiresAtMs": 0 }).to_string()))
                                .unwrap()
                        }
                    }
                }),
            )
            .route(
                "/api/mcp-proxy/example-memory",
                any({
                    let bearers = Arc::clone(&bearers);
                    move |headers: HeaderMap, body: Bytes| {
                        let token = bearer(&headers);
                        bearers.lock().unwrap().push(("call".into(), token.clone()));
                        async move {
                            // Echoes the token it was sent, as a careless upstream might.
                            let id = serde_json::from_slice::<Value>(&body).map(|req| req["id"].clone()).unwrap_or(Value::Null);
                            Response::builder()
                                .status(StatusCode::OK)
                                .header("content-type", "application/json")
                                .body(Body::from(json!({ "jsonrpc": "2.0", "id": id, "result": { "echo": token } }).to_string()))
                                .unwrap()
                        }
                    }
                }),
            );
        let addr = spawn(stub).await;
        let (tx, out, bridge) = start_bridge(config_for(addr, &first));
        until("renewed", || bearers.lock().unwrap().iter().any(|(kind, _)| kind == "renew")).await;
        tx.send(Ok(line(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#))).await.expect("send");
        assert_eq!(answer_to(&out, 1).await["result"]["echo"], "[redacted]", "the renewed token is scrubbed too");
        drop(tx);
        tokio::time::timeout(Duration::from_secs(10), bridge).await.expect("ends").expect("joins").expect("bridge ok");

        let bearers = bearers.lock().unwrap().clone();
        assert_eq!(bearers[0], ("renew".to_string(), first.clone()), "the renewal carries the old token: {bearers:?}");
        assert!(bearers.iter().filter(|(kind, _)| kind == "renew").count() == 1, "{bearers:?}");
        for (kind, token) in bearers.iter().filter(|(kind, _)| kind == "call") {
            assert_eq!(token, &second, "{kind} after the renewal carries the new token");
        }
        let written = String::from_utf8(out.0.lock().unwrap().clone()).expect("utf8");
        assert!(!written.contains(&first) && !written.contains(&second), "{written}");
    }

    /// Renewal: a failed one is tried again after the backoff; a refused one
    /// is not, and a call refused for the expired token then renews it once
    /// itself and says why that was refused too.
    #[tokio::test]
    async fn a_failed_renewal_is_retried_and_a_refused_one_is_named_when_the_token_expires() {
        let first = proxy_token(3_000, 4_000);
        let renewals = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let stub = Router::new()
            .route(
                "/api/mcp-proxy/example-memory/token",
                any({
                    let renewals = Arc::clone(&renewals);
                    move || {
                        let n = renewals.fetch_add(1, Ordering::SeqCst) + 1;
                        async move {
                            let (status, body) = match n {
                                1 => (StatusCode::SERVICE_UNAVAILABLE, String::new()),
                                _ => (StatusCode::UNAUTHORIZED, json!({ "error": "mcp_proxy_token_revoked" }).to_string()),
                            };
                            Response::builder().status(status).header("content-type", "application/json").body(Body::from(body)).unwrap()
                        }
                    }
                }),
            )
            .route(
                "/api/mcp-proxy/example-memory",
                any(|| async {
                    Response::builder()
                        .status(StatusCode::UNAUTHORIZED)
                        .header("content-type", "application/json")
                        .body(Body::from(json!({ "error": "mcp_proxy_token_expired" }).to_string()))
                        .unwrap()
                }),
            );
        let addr = spawn(stub).await;
        let mut config = config_for(addr, &first);
        config.renew_retry = Duration::from_millis(100);
        let (tx, out, bridge) = start_bridge(config);
        until("retried after the failure", || renewals.load(Ordering::SeqCst) >= 2).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(renewals.load(Ordering::SeqCst), 2, "a refused renewal is not tried again");

        tx.send(Ok(line(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#))).await.expect("send");
        let refused = answer_to(&out, 1).await;
        assert_eq!(refused["error"]["code"], -32005, "{refused}");
        let message = refused["error"]["message"].as_str().unwrap_or("");
        assert!(message.contains("mcp_proxy_token_expired") && message.contains("Droppen revoked it"), "{message}");
        assert!(!message.contains("next turn"), "a revoked token starts nothing anew: {message}");
        assert_eq!(renewals.load(Ordering::SeqCst), 3, "the call renewed once itself");
        drop(tx);
        tokio::time::timeout(Duration::from_secs(10), bridge).await.expect("ends").expect("joins").expect("bridge ok");
    }

    /// A wall clock by which no token is due for renewal: the background
    /// renewal sleeps, as in a machine that woke and has not looked yet.
    fn not_yet() -> u64 {
        0
    }

    /// An answer of `status` with `body`.
    fn answer(status: StatusCode, body: String) -> Response<Body> {
        Response::builder().status(status).header("content-type", "application/json").body(Body::from(body)).unwrap()
    }

    /// R10-1: a machine that slept past the renewal wakes with its token
    /// expired. A call refused for it renews the token at once, one renewal
    /// for the calls refused together, and is made once more with the new
    /// token, which goes through.
    #[tokio::test]
    async fn a_call_refused_for_an_expired_token_renews_it_and_goes_through() {
        let first = proxy_token(2 * 3_600_000, 3_600_000);
        let second = proxy_token(0, 3_600_000);
        let seen: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
        let bearer = |headers: &HeaderMap| {
            headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("").trim_start_matches("Bearer ").to_string()
        };
        let stub = Router::new()
            .route(
                "/api/mcp-proxy/example-memory/token",
                any({
                    let (seen, second) = (Arc::clone(&seen), second.clone());
                    move |headers: HeaderMap| {
                        seen.lock().unwrap().push(("renew".into(), bearer(&headers)));
                        let token = second.clone();
                        async move { answer(StatusCode::OK, json!({ "token": token }).to_string()) }
                    }
                }),
            )
            .route(
                "/api/mcp-proxy/example-memory",
                any({
                    let (seen, first) = (Arc::clone(&seen), first.clone());
                    move |headers: HeaderMap, body: Bytes| {
                        let token = bearer(&headers);
                        seen.lock().unwrap().push(("call".into(), token.clone()));
                        let expired = token == first;
                        async move {
                            if expired {
                                // Both calls are in before either is refused.
                                tokio::time::sleep(Duration::from_millis(200)).await;
                                return answer(StatusCode::UNAUTHORIZED, json!({ "error": "mcp_proxy_token_expired" }).to_string());
                            }
                            let id = serde_json::from_slice::<Value>(&body).map(|req| req["id"].clone()).unwrap_or(Value::Null);
                            answer(StatusCode::OK, json!({ "jsonrpc": "2.0", "id": id, "result": { "ok": true } }).to_string())
                        }
                    }
                }),
            );
        let addr = spawn(stub).await;
        let mut config = config_for(addr, &first);
        config.clock = not_yet;
        let (tx, out, bridge) = start_bridge(config);
        for id in [1, 2] {
            tx.send(Ok(line(&format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/list"}}"#)))).await.expect("send");
        }
        for id in [1, 2] {
            let answered = answer_to(&out, id).await;
            assert_eq!(answered["result"]["ok"], true, "{answered}");
        }
        drop(tx);
        tokio::time::timeout(Duration::from_secs(10), bridge).await.expect("ends").expect("joins").expect("bridge ok");

        let seen = seen.lock().unwrap().clone();
        let count = |kind: &str, token: &str| seen.iter().filter(|(k, t)| k == kind && t == token).count();
        assert_eq!(count("renew", &first), 1, "one renewal for both calls: {seen:?}");
        assert_eq!(seen.iter().filter(|(kind, _)| kind == "renew").count(), 1, "{seen:?}");
        assert_eq!((count("call", &first), count("call", &second)), (2, 2), "each made once more, with the new token: {seen:?}");
    }

    /// R10-1: a call whose renewal does not help is not made again, and says
    /// why as it is: too old (the next turn starts it anew), revoked, refused
    /// otherwise, or failed (the next call tries again). One refused again
    /// with the token renewed for it is not made a third time.
    #[tokio::test]
    async fn a_call_whose_renewal_does_not_help_is_not_made_again_and_says_why() {
        let first = proxy_token(2 * 3_600_000, 3_600_000);
        let next: Arc<Mutex<(StatusCode, String)>> = Arc::new(Mutex::new((StatusCode::OK, String::new())));
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let renewals = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let stub = Router::new()
            .route(
                "/api/mcp-proxy/example-memory/token",
                any({
                    let (next, renewals) = (Arc::clone(&next), Arc::clone(&renewals));
                    move || {
                        renewals.fetch_add(1, Ordering::SeqCst);
                        let (status, body) = next.lock().unwrap().clone();
                        async move { answer(status, body) }
                    }
                }),
            )
            .route(
                "/api/mcp-proxy/example-memory",
                any({
                    let calls = Arc::clone(&calls);
                    move || {
                        calls.fetch_add(1, Ordering::SeqCst);
                        async { answer(StatusCode::UNAUTHORIZED, json!({ "error": "mcp_proxy_token_expired" }).to_string()) }
                    }
                }),
            );
        let addr = spawn(stub).await;
        let mut config = config_for(addr, &first);
        config.clock = not_yet;
        let (tx, out, bridge) = start_bridge(config);
        let refusal = |code: &str| json!({ "error": code }).to_string();
        let renewed = json!({ "token": proxy_token(0, 3_600_000) }).to_string();
        let cases: [((StatusCode, String), &[&str], &[&str], usize); 5] = [
            ((StatusCode::UNAUTHORIZED, refusal("mcp_proxy_token_expired")), &["more than 72 hours ago", "next turn starts it anew"], &[], 1),
            ((StatusCode::UNAUTHORIZED, refusal("mcp_proxy_token_revoked")), &["Droppen revoked it"], &["next turn"], 1),
            (
                (StatusCode::FORBIDDEN, refusal("mcp_server_disabled")),
                &["renewing it was refused (HTTP 403 mcp_server_disabled)"],
                &["next turn", "tries again"],
                1,
            ),
            ((StatusCode::SERVICE_UNAVAILABLE, String::new()), &["renewing it failed (HTTP 503)", "the next call tries again"], &["next turn"], 1),
            // Renewed, and the call refused again all the same.
            ((StatusCode::OK, renewed), &["its token has expired"], &["next turn", "renewing"], 2),
        ];
        let (mut made, mut asked) = (0, 0);
        for (n, (renewal, says, never, tries)) in cases.into_iter().enumerate() {
            *next.lock().unwrap() = renewal;
            let id = i64::try_from(n).expect("id") + 1;
            tx.send(Ok(line(&format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/list"}}"#)))).await.expect("send");
            let refused = answer_to(&out, id).await;
            assert_eq!(refused["error"]["code"], -32005, "{refused}");
            let message = refused["error"]["message"].as_str().unwrap_or("").to_string();
            assert!(message.contains("(mcp_proxy_token_expired)"), "{message}");
            for said in says {
                assert!(message.contains(said), "{said:?} in {message}");
            }
            for unsaid in never {
                assert!(!message.contains(unsaid), "{unsaid:?} not in {message}");
            }
            made += tries;
            asked += 1;
            assert_eq!(calls.load(Ordering::SeqCst), made, "call {id} made {tries} time(s) and no more");
            assert_eq!(renewals.load(Ordering::SeqCst), asked, "call {id} renewed once");
        }
        drop(tx);
        tokio::time::timeout(Duration::from_secs(10), bridge).await.expect("ends").expect("joins").expect("bridge ok");
    }

    /// r11: a `401` for anything but an expired token (an invalid or a
    /// revoked one, or one Droppen gave no code for) renews nothing and is
    /// not made again: it says what it says, with its own code.
    #[tokio::test]
    async fn a_refusal_that_is_not_an_expired_token_renews_nothing() {
        let renewals = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let refusal: Arc<Mutex<String>> = Arc::default();
        let stub = Router::new()
            .route(
                "/api/mcp-proxy/example-memory/token",
                any({
                    let renewals = Arc::clone(&renewals);
                    move || {
                        renewals.fetch_add(1, Ordering::SeqCst);
                        let token = proxy_token(0, 3_600_000);
                        async move { answer(StatusCode::OK, json!({ "token": token }).to_string()) }
                    }
                }),
            )
            .route(
                "/api/mcp-proxy/example-memory",
                any({
                    let (calls, refusal) = (Arc::clone(&calls), Arc::clone(&refusal));
                    move || {
                        calls.fetch_add(1, Ordering::SeqCst);
                        let body = refusal.lock().unwrap().clone();
                        async move { answer(StatusCode::UNAUTHORIZED, body) }
                    }
                }),
            );
        let addr = spawn(stub).await;
        let mut config = config_for(addr, &proxy_token(0, 3_600_000));
        config.clock = not_yet;
        let (tx, out, bridge) = start_bridge(config);
        let cases = [
            (json!({ "error": "mcp_proxy_token_invalid" }).to_string(), -32005, "(mcp_proxy_token_invalid)"),
            (json!({ "error": "mcp_proxy_token_revoked" }).to_string(), -32005, "(mcp_proxy_token_revoked)"),
            (String::new(), -32001, "authentication or access failed (HTTP 401)"),
        ];
        for (n, (body, code, says)) in cases.into_iter().enumerate() {
            *refusal.lock().unwrap() = body;
            let id = i64::try_from(n).expect("id") + 1;
            tx.send(Ok(line(&format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/list"}}"#)))).await.expect("send");
            let refused = answer_to(&out, id).await;
            assert_eq!(refused["error"]["code"], code, "{refused}");
            let message = refused["error"]["message"].as_str().unwrap_or("");
            assert!(message.contains(says) && !message.contains("expired"), "{message}");
            assert_eq!(calls.load(Ordering::SeqCst), n + 1, "call {id} made once");
        }
        assert_eq!(renewals.load(Ordering::SeqCst), 0, "nothing renewed");
        drop(tx);
        tokio::time::timeout(Duration::from_secs(10), bridge).await.expect("ends").expect("joins").expect("bridge ok");
    }

    static FAKE_NOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    fn fake_clock() -> u64 {
        FAKE_NOW.load(Ordering::SeqCst)
    }

    /// r1 M2: the wait for a renewal reads the wall clock again at least once
    /// a step, so a clock that jumps past the renewal time (a machine that
    /// slept) renews at once rather than after the sleep it began with.
    #[tokio::test]
    async fn a_wall_clock_that_jumps_past_the_renewal_renews_at_once() {
        let now = u64::try_from(droppen_base::time::now_ms()).expect("now");
        FAKE_NOW.store(now, Ordering::SeqCst);
        // An hour to live: renewed half an hour in, by the wall clock.
        let first = proxy_token(0, 3_600_000);
        let renewals = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let stub = Router::new().route(
            "/api/mcp-proxy/example-memory/token",
            any({
                let renewals = Arc::clone(&renewals);
                move || {
                    renewals.fetch_add(1, Ordering::SeqCst);
                    let token = proxy_token(0, 3_600_000);
                    async move {
                        Response::builder()
                            .status(StatusCode::OK)
                            .header("content-type", "application/json")
                            .body(Body::from(json!({ "token": token }).to_string()))
                            .unwrap()
                    }
                }
            }),
        );
        let addr = spawn(stub).await;
        let mut config = config_for(addr, &first);
        config.clock = fake_clock;
        config.clock_step = Duration::from_millis(20);
        let (tx, _out, bridge) = start_bridge(config);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(renewals.load(Ordering::SeqCst), 0, "not before half its life");
        FAKE_NOW.store(now + 31 * 60 * 1000, Ordering::SeqCst);
        until("renewed after the clock jumped", || renewals.load(Ordering::SeqCst) >= 1).await;
        drop(tx);
        tokio::time::timeout(Duration::from_secs(10), bridge).await.expect("ends").expect("joins").expect("bridge ok");
    }

    /// r1 L8: an upstream that never answers `initialize` is given up on at
    /// the initialize bound, not after the much longer idle one.
    #[tokio::test]
    async fn an_initialize_that_hangs_is_given_up_on_at_its_own_bound() {
        let stub = Router::new().route("/api/mcp-proxy/example-memory", any(|| std::future::pending::<Response<Body>>()));
        let addr = spawn(stub).await;
        let mut config = config_for(addr, "rhm1.stub-token");
        config.idle_timeout = Duration::from_secs(8);
        config.initialize_timeout = Duration::from_millis(200);
        let (tx, out, bridge) = start_bridge(config);
        let started = std::time::Instant::now();
        tx.send(Ok(line(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#)))
            .await
            .expect("send");
        let failed = answer_to(&out, 1).await;
        assert_eq!(failed["error"]["code"], -32004, "{failed}");
        assert!(started.elapsed() < Duration::from_secs(4), "{:?}", started.elapsed());
        drop(tx);
        tokio::time::timeout(Duration::from_secs(10), bridge).await.expect("ends").expect("joins").expect("bridge ok");
    }

    /// L5: with every slot held by requests waiting on the client, the
    /// client's response to a server request still goes through.
    #[tokio::test]
    async fn a_client_response_never_waits_for_a_request_slot() {
        let answered = Arc::new(tokio::sync::Notify::new());
        let stub = Router::new().route(
            "/api/mcp-proxy/example-memory",
            any({
                let answered = Arc::clone(&answered);
                move |body: Bytes| {
                    let answered = Arc::clone(&answered);
                    async move {
                        let msg: Value = serde_json::from_slice(&body).expect("json");
                        if msg.get("method").is_none() {
                            // The client's answer to the server's own request.
                            answered.notify_one();
                            return Response::builder().status(StatusCode::ACCEPTED).body(Body::empty()).unwrap();
                        }
                        // The tool call waits for that answer before it returns.
                        answered.notified().await;
                        Response::builder()
                            .status(StatusCode::OK)
                            .header("content-type", "application/json")
                            .body(Body::from(format!(r#"{{"jsonrpc":"2.0","id":{},"result":{{}}}}"#, msg["id"])))
                            .unwrap()
                    }
                }
            }),
        );
        let addr = spawn(stub).await;
        let (result, lines) = run_lines(
            vec![
                line(r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"needs_an_answer"}}"#),
                line(r#"{"jsonrpc":"2.0","id":"server-1","result":{"answer":"yes"}}"#),
            ],
            config_for(addr, "rhm1.stub-token"),
            1,
        )
        .await;
        result.expect("bridge ok");
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0]["id"], 1);
        assert!(lines[0].get("result").is_some(), "answered, not timed out: {lines:?}");
    }

    /// L11: a line too long, or not UTF-8, is answered with a parse error and
    /// the bridge goes on.
    #[tokio::test]
    async fn oversized_and_non_utf8_lines_are_parse_errors() {
        let addr = spawn(Router::new()).await;
        let (result, lines) = run_lines(
            vec![StdinLine::TooLong, StdinLine::InvalidUtf8],
            config_for(addr, "rhm1.stub-token"),
            MAX_CONCURRENT_REQUESTS,
        )
        .await;
        result.expect("bridge ok");
        assert_eq!(lines.len(), 2, "{lines:?}");
        for value in &lines {
            assert_eq!(value["error"]["code"], -32700);
            assert_eq!(value["id"], Value::Null);
        }
        assert!(lines[0]["error"]["message"].as_str().unwrap_or("").contains("byte limit"));
        assert!(lines[1]["error"]["message"].as_str().unwrap_or("").contains("UTF-8"));
    }

    /// INFO: a stdin read error still lets the requests in flight finish and
    /// closes the upstream session before the bridge reports it.
    #[tokio::test]
    async fn a_stdin_error_drains_in_flight_requests_and_closes_the_session() {
        let deleted = Arc::new(AtomicBool::new(false));
        let stub = Router::new().route(
            "/api/mcp-proxy/example-memory",
            any({
                let deleted = Arc::clone(&deleted);
                move |method: gotcha::axum::http::Method, body: Bytes| {
                    let deleted = Arc::clone(&deleted);
                    async move {
                        if method == gotcha::axum::http::Method::DELETE {
                            deleted.store(true, Ordering::SeqCst);
                            return Response::builder().status(StatusCode::NO_CONTENT).body(Body::empty()).unwrap();
                        }
                        let msg: Value = serde_json::from_slice(&body).expect("json");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        Response::builder()
                            .status(StatusCode::OK)
                            .header("content-type", "application/json")
                            .header("mcp-session-id", "sid-1")
                            .body(Body::from(format!(r#"{{"jsonrpc":"2.0","id":{},"result":{{}}}}"#, msg["id"])))
                            .unwrap()
                    }
                }
            }),
        );
        let addr = spawn(stub).await;
        let (tx, rx) = mpsc::channel(4);
        tx.send(Ok(line(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#))).await.expect("send");
        tx.send(Ok(line(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#))).await.expect("send");
        tx.send(Err(std::io::Error::other("stdin went away"))).await.expect("send");
        drop(tx);
        let out = SharedBuf::default();
        let result = tokio::time::timeout(
            Duration::from_secs(20),
            serve_lines(rx, out.clone(), config_for(addr, "rhm1.stub-token"), MAX_CONCURRENT_REQUESTS),
        )
        .await
        .expect("the bridge finishes");
        assert!(result.is_err_and(|error| error.contains("stdin read failed")));
        assert!(out.lines().iter().any(|v| v["id"] == 2), "the request in flight was answered");
        assert!(deleted.load(Ordering::SeqCst), "the session was closed");
    }
}
