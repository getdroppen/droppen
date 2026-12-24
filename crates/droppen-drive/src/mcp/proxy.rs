//! Loopback Streamable HTTP proxy for extra MCP servers (`/api/mcp-proxy/{id}`).
//!
//! # Security & Operational Policy
//!
//! * **Credential confinement**: Real upstream URLs and headers (e.g.
//!   `Authorization`, API keys) stay strictly inside the Droppen server process.
//!   Clients (`droppen mcp-bridge` or native HTTP ACP agents) authenticate to
//!   this loopback endpoint using a scoped `rhm1` token (see [`super::token`]).
//!   The client's `Authorization` header is stripped and never forwarded; only
//!   an allowlist of MCP protocol headers plus the stored server headers from
//!   `instance_db` are sent upstream.
//! * **Who refused**: the proxy's own refusals keep their status and carry a
//!   stable `error` code: `401` for the token (`mcp_proxy_token_invalid`,
//!   `mcp_proxy_token_expired`, `mcp_proxy_token_revoked`), `403` for scope
//!   (`mcp_proxy_server_mismatch`, `mcp_proxy_agent_not_allowed`,
//!   `mcp_server_disabled`), `404` (`mcp_server_not_found`), `429`
//!   (`mcp_proxy_busy`). An upstream that refuses the stored credentials
//!   (`401`/`403`) is answered with `502` and `error: "upstream_auth_failed"`,
//!   its status in `X-Droppen-Upstream-Status`, so a client never mistakes it
//!   for a token of its own to replace.
//! * **Upstream redirect policy**: Redirects are disabled
//!   (`reqwest::redirect::Policy::none()`). A `3xx` response from upstream is
//!   never followed and is mapped to `502 Bad Gateway` without leaking the
//!   `Location` header, preventing configured credentials from being sent to a
//!   different host.
//! * **Timeouts**:
//!   * TCP/TLS connect timeout: [`PROXY_CONNECT_TIMEOUT`] (10 s).
//!   * Request + response-headers timeout (and JSON body read timeout):
//!     `server.effective_timeout_secs()` (default 30 s, configurable 1..=300 s).
//!   * `DELETE` session teardown timeout: capped at [`PROXY_DELETE_TIMEOUT_SECS`] (5 s).
//!   * SSE (`text/event-stream`) per-chunk idle timeout:
//!     `max(server_timeout, PROXY_SSE_MIN_IDLE_TIMEOUT)` (at least 60 s).
//!   * SSE total stream duration cap: [`PROXY_SSE_MAX_DURATION`] (600 s), a
//!     client that stays connected without reading included.
//! * **Size and concurrency limits**:
//!   * Request body cap (`POST`): [`MAX_PROXY_REQUEST_BYTES`] (16 MiB).
//!   * Response body cap (JSON or cumulative SSE bytes, a hosted `stdio`
//!     server's event stream included): [`MAX_PROXY_RESPONSE_BYTES`] (16 MiB).
//!   * Non-JSON error snippet cap: [`MAX_PROXY_ERROR_BYTES`] (4 KiB).
//!   * At most [`super::MAX_PROXY_CONCURRENCY`] requests per server at once,
//!     an SSE stream holding its slot until it ends; the next gets `429`.
//! * **Redaction**: All UTF-8 JSON bodies, line-by-line SSE chunks, and error
//!   snippets pass through one [`Redactor`] snapshot of the stored secrets,
//!   taken when the request arrives, before leaving the proxy, scrubbing
//!   configured upstream secrets even if an upstream server reflects them in a
//!   response. JSON (a body, an SSE `data:` line) is redacted on its decoded
//!   strings, whatever escapes the upstream's encoder chose. An error snippet
//!   is redacted before it is clipped.
//! * **Upstream sessions**: for an HTTP server, `Mcp-Session-Id` is passed
//!   through as is and is not bound to the token's session: a session holding
//!   a token for this server and knowing another session's id could drive that
//!   upstream session. Every session reaches the upstream with the same stored
//!   credentials, so this grants nothing those credentials do not. For a
//!   hosted `stdio` server the id is this server's own, bound to the session,
//!   its process, the server and its generation ([`super::host`]).

mod forward;

use std::sync::Arc;
use std::time::Duration;
#[cfg(test)]
use std::time::Instant;

use futures_util::stream;
use gotcha::axum::body::{Body, Bytes};
#[cfg(test)]
use gotcha::axum::http::header::HeaderName;
use gotcha::axum::http::header::{self, HeaderValue};
use gotcha::axum::http::{HeaderMap, Method, StatusCode};
use gotcha::axum::response::{IntoResponse, Response};
use gotcha::State;
use serde_json::{json, Value};
use tokio::sync::{mpsc, OwnedSemaphorePermit};

use droppen_http::error::ApiError;
use droppen_http::extract::ApiPath;

use super::host::{Answers, HostError, Hosted, Reply, STDIO_START_TIMEOUT};
use super::redact::Redactor;
use super::routes::McpState;
use super::store::{validate_server_id, McpServer, McpTransport};
use super::token::{mint_token_with_secret_at, McpProxyCaller, TokenScope, DEFAULT_TOKEN_TTL};

use forward::{build_response, delete_timeout, forward_request, redact_off_thread, safe_client_header, send_by, upstream};
#[cfg(test)]
use forward::{Upstream, REDACT_OFF_THREAD_BYTES};

/// Maximum `POST /api/mcp-proxy/{id}` request body size (16 MiB).
pub const MAX_PROXY_REQUEST_BYTES: usize = 16 * 1024 * 1024;
/// Maximum upstream response payload forwarded per request (16 MiB), applied
/// to both buffered JSON bodies and cumulative SSE bytes.
pub const MAX_PROXY_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum non-JSON upstream error snippet retained and redacted (4 KiB).
pub const MAX_PROXY_ERROR_BYTES: usize = 4 * 1024;

/// TCP/TLS connect timeout when dialing an upstream HTTP MCP server.
pub const PROXY_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Upper bound on `DELETE` session-close timeout (seconds).
pub const PROXY_DELETE_TIMEOUT_SECS: u32 = 5;
/// Minimum per-chunk idle timeout for `text/event-stream` responses.
pub const PROXY_SSE_MIN_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// Maximum wall-clock duration of a single proxied SSE response stream.
pub const PROXY_SSE_MAX_DURATION: Duration = Duration::from_secs(600);

/// Response header carrying the status of an upstream that refused the stored
/// credentials (the proxy answers `502 upstream_auth_failed`).
pub const UPSTREAM_STATUS_HEADER: &str = "x-droppen-upstream-status";

/// Header name used by stateful Streamable HTTP MCP servers.
const HEADER_MCP_SESSION_ID: &str = "mcp-session-id";

/// Configurable limits for [`forward_request`], exposed for deterministic tests.
#[derive(Debug, Clone, Copy)]
struct ProxyLimits {
    max_response_bytes: usize,
    sse_min_idle: Duration,
    sse_max_duration: Duration,
}

impl Default for ProxyLimits {
    fn default() -> Self {
        Self {
            max_response_bytes: MAX_PROXY_RESPONSE_BYTES,
            sse_min_idle: PROXY_SSE_MIN_IDLE_TIMEOUT,
            sse_max_duration: PROXY_SSE_MAX_DURATION,
        }
    }
}

/// `POST /api/mcp-proxy/{id}` — forward a Streamable HTTP JSON-RPC request,
/// notification, or batch to the configured upstream MCP server.
pub(crate) async fn proxy_post(
    State(state): State<McpState>,
    caller: McpProxyCaller,
    ApiPath(id): ApiPath<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let call = ProxyCall {
        state: &state,
        caller: &caller,
    };
    let (server, permit) = call.admit(&id)?;
    if server.transport == McpTransport::Stdio {
        return call.stdio_post(&server, &headers, body, permit).await;
    }
    let timeout = Duration::from_secs(u64::from(server.effective_timeout_secs()));
    let upstream = upstream(&state, &server, permit);
    forward_request(upstream, Method::POST, &headers, Some(body), timeout, ProxyLimits::default()).await
}

/// `DELETE /api/mcp-proxy/{id}` — forward a Streamable HTTP session teardown
/// (`Mcp-Session-Id`) to the configured upstream MCP server.
pub(crate) async fn proxy_delete(
    State(state): State<McpState>,
    caller: McpProxyCaller,
    ApiPath(id): ApiPath<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let call = ProxyCall {
        state: &state,
        caller: &caller,
    };
    let (server, permit) = call.admit(&id)?;
    if server.transport == McpTransport::Stdio {
        let hosted = call.stdio_session(&server, &headers)?;
        // Waited for, but not cut short by a client that stops waiting.
        state.drive.mcp.stdio().stop(hosted.sid(), "its client closed it").await;
        return build_response(StatusCode::NO_CONTENT, HeaderMap::new(), Body::empty());
    }
    let timeout = delete_timeout(&server);
    let upstream = upstream(&state, &server, permit);
    forward_request(upstream, Method::DELETE, &headers, None, timeout, ProxyLimits::default()).await
}

/// `GET /api/mcp-proxy/{id}` — forward a Streamable HTTP server-initiated SSE
/// stream request to the configured upstream MCP server.
pub(crate) async fn proxy_get(
    State(state): State<McpState>,
    caller: McpProxyCaller,
    ApiPath(id): ApiPath<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let call = ProxyCall {
        state: &state,
        caller: &caller,
    };
    let (server, permit) = call.admit(&id)?;
    if server.transport == McpTransport::Stdio {
        // A hosted server's messages go out on the request they belong to.
        return Err(ApiError::new(StatusCode::METHOD_NOT_ALLOWED, "a server that runs a local command opens no stream of its own"));
    }
    let timeout = Duration::from_secs(u64::from(server.effective_timeout_secs()));
    let upstream = upstream(&state, &server, permit);
    forward_request(upstream, Method::GET, &headers, None, timeout, ProxyLimits::default()).await
}

/// `POST /api/mcp-proxy/{id}/token` — the caller's token again, the same
/// scope with a fresh lifetime, for a bridge whose session outlives one.
/// Checked as a proxied request is (the guard has verified the token), so a
/// revoked session, an ended process, another generation, an agent the filter
/// leaves out or a disabled server gets no new token. A token past its expiry
/// is renewed here, and only here, up to [`super::lease::RENEWAL_GRACE`] past
/// it ([`super::lease::renewable`]): a bridge that slept through its renewal
/// renews on waking. The token is in the answer only: it is never logged.
pub(crate) async fn renew_token(
    State(state): State<McpState>,
    caller: McpProxyCaller,
    ApiPath(id): ApiPath<String>,
) -> Result<Response, ApiError> {
    ProxyCall {
        state: &state,
        caller: &caller,
    }
    .renew(&id, async {})
    .await
}

/// Request-scoped proxy state and authenticated caller shared by proxy helpers.
#[derive(Clone, Copy)]
struct ProxyCall<'a> {
    state: &'a McpState,
    caller: &'a McpProxyCaller,
}

impl ProxyCall<'_> {
    /// That `caller`'s token is still good for its session and its process: the
    /// session is not revoked, and the process it was issued to still runs.
    fn ensure_current(&self) -> Result<(), ApiError> {
        let ProxyCall { state, caller } = *self;
        if state.drive.mcp.is_revoked(caller) {
            return Err(ApiError::hinted(StatusCode::UNAUTHORIZED, "mcp_proxy_token_revoked", "this session's MCP proxy tokens have been revoked"));
        }
        if !super::lease::is_live(&state.drive.paths, caller) {
            return Err(ApiError::hinted(StatusCode::UNAUTHORIZED, "mcp_proxy_token_revoked", "the process this MCP proxy token was issued to has ended"));
        }
        Ok(())
    }

    /// [`renew_token`], with `between` run after the checks and before the new
    /// token is minted: where a revocation can land, for the tests.
    async fn renew(&self, id: &str, between: impl std::future::Future<Output = ()>) -> Result<Response, ApiError> {
        let ProxyCall { state, caller } = *self;
        if !super::lease::renewable(caller) {
            return Err(ApiError::hinted(
                StatusCode::UNAUTHORIZED,
                "mcp_proxy_token_expired",
                "this MCP proxy token expired too long ago to be renewed",
            ));
        }
        self.authorize_and_load(id)?;
        let paths = &state.drive.paths;
        let secret = droppen_notify::notify::store::read_secret(paths)
            .await
            .ok_or_else(|| ApiError::internal("no MCP proxy signing secret"))?;
        between.await;
        let scope = TokenScope {
            source: caller.source(),
            session_id: caller.session_id(),
            agent_id: caller.agent_id(),
            server_id: caller.server_id(),
            generation: caller.generation(),
            nonce: caller.nonce(),
        };
        let now = u64::try_from(droppen_base::time::now_ms()).unwrap_or(0);
        let token = mint_token_with_secret_at(&secret, paths.instance(), scope, now, DEFAULT_TOKEN_TTL)
            .ok_or_else(|| ApiError::internal("cannot mint an MCP proxy token"))?;
        // Checked again now the new token exists: a revocation or the end of
        // the process that landed since the first check would otherwise miss it
        // (its watermark falls before the new token's issue). One that lands
        // after this one is at or after the new token's issue, and refuses it.
        self.ensure_current()?;
        super::lease::issued(paths, caller);
        let expires_at_ms = now.saturating_add(u64::try_from(DEFAULT_TOKEN_TTL.as_millis()).unwrap_or(u64::MAX));
        tracing::info!(server_id = %id, session = %caller.session_key(), "mcp proxy: renewed a session's token");
        let mut response = gotcha::Json(serde_json::json!({ "token": token, "expiresAtMs": expires_at_ms })).into_response();
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        Ok(response)
    }

    /// The hosted process the request names (`Mcp-Session-Id`), if it is the
    /// caller's own upstream session with this server as it is now. One that
    /// runs another configuration than the server's now (a change raced its
    /// start) is stopped, and gone for the caller too, whose bridge starts one
    /// as the server is.
    fn stdio_session(&self, server: &McpServer, headers: &HeaderMap) -> Result<Arc<Hosted>, ApiError> {
        let ProxyCall { state, caller } = *self;
        let sid = safe_client_header(headers, HEADER_MCP_SESSION_ID)
            .ok_or_else(|| refuse(StatusCode::BAD_REQUEST, "mcp_session_required", "send initialize first, then its Mcp-Session-Id"))?;
        let gone = || refuse(StatusCode::NOT_FOUND, "mcp_session_not_found", "no such session: initialize again");
        let hosted = state
            .drive
            .mcp
            .stdio()
            .get(sid)
            .filter(|hosted| hosted.belongs_to(&caller.session_key(), &server.id, &server.generation, caller.nonce()))
            .ok_or_else(gone)?;
        if !hosted.runs(server) {
            hosted.stop_in_background("its server was changed");
            return Err(gone());
        }
        Ok(hosted)
    }

    /// `POST` to a server that runs a local command, hosted by this server
    /// ([`super::host`]): `initialize` starts its process and names it; a request
    /// is answered as an event stream of what the process says for it; anything
    /// else is handed over and accepted.
    async fn stdio_post(&self, server: &McpServer, headers: &HeaderMap, body: Bytes, permit: OwnedSemaphorePermit) -> Result<Response, ApiError> {
        let ProxyCall { state, caller } = *self;
        let message: Value =
            serde_json::from_slice(&body).map_err(|_| refuse(StatusCode::BAD_REQUEST, "mcp_invalid_json", "the request is not JSON"))?;
        if !message.is_object() {
            return Err(refuse(
                StatusCode::BAD_REQUEST,
                "mcp_batch_unsupported",
                "a server that runs a local command takes one message at a time",
            ));
        }
        let hosts = state.drive.mcp.stdio();
        let timeout = Duration::from_secs(u64::from(server.effective_timeout_secs()));
        if message.get("method").and_then(Value::as_str) == Some("initialize") {
            let store = state.drive.mcp.store();
            let started = hosts.start(server, || store.get(&server.id), &caller.session_key(), caller.nonce()).await;
            let hosted = started.map_err(|error| match error {
                HostError::Full => refuse(
                    StatusCode::TOO_MANY_REQUESTS,
                    "mcp_stdio_capacity",
                    "this server, or this session's agent with it, runs as many processes as it may; close a session or retry later",
                ),
                HostError::Unstartable(said) => {
                    ApiError::new(StatusCode::BAD_GATEWAY, Redactor::snapshot(&state.drive.injections.host).redact(&said))
                }
                HostError::Gone if !super::lease::is_live(&state.drive.paths, caller) => refuse(
                    StatusCode::UNAUTHORIZED,
                    "mcp_proxy_token_revoked",
                    "the agent process this token was issued to ended",
                ),
                HostError::Gone => refuse(StatusCode::BAD_GATEWAY, "mcp_server_exited", "the MCP server exited"),
                HostError::Changed => refuse(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "mcp_server_changed",
                    "the MCP server was changed while it started; initialize again",
                ),
            })?;
            let unclaimed = Unclaimed(Some(Arc::clone(&hosted)));
            let redactor = hosted_redactor(state, &hosted);
            // Its own time to start, whatever the server's timeout: a command
            // fetched on its first run takes a while.
            let answer = {
                let _init_guard = hosted.begin_initialize();
                match hosted.exchange(&message).await {
                    Ok(answers) => last_within(answers, STDIO_START_TIMEOUT).await,
                    Err(_) => None,
                }
            };
            let Some(answer) = answer else {
                if !super::lease::is_live(&state.drive.paths, caller) {
                    return Err(refuse(
                        StatusCode::UNAUTHORIZED,
                        "mcp_proxy_token_revoked",
                        "the agent process this token was issued to ended",
                    ));
                }
                return Err(refuse(StatusCode::GATEWAY_TIMEOUT, "mcp_server_silent", "the MCP server did not answer initialize"));
            };
            if !super::lease::is_live(&state.drive.paths, caller) {
                return Err(refuse(
                    StatusCode::UNAUTHORIZED,
                    "mcp_proxy_token_revoked",
                    "the agent process this token was issued to ended",
                ));
            }
            let mut out = HeaderMap::new();
            out.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
            // It will not work with this client unless it accepted: its refusal
            // is the answer, and it is stopped.
            if answer.succeeded() {
                if let Ok(sid) = HeaderValue::from_str(hosted.sid()) {
                    out.insert(HEADER_MCP_SESSION_ID, sid);
                    unclaimed.keep();
                }
            }
            let body = redact_off_thread(&redactor, answer.text, Redactor::redact_json).await;
            return build_response(StatusCode::OK, out, Body::from(body));
        }
        let hosted = self.stdio_session(server, headers)?;
        let gone = || refuse(StatusCode::NOT_FOUND, "mcp_session_not_found", "no such session: initialize again");
        if message.get("method").is_none() || message.get("id").is_none() {
            hosted.send(&message).await.map_err(|_| gone())?;
            return build_response(StatusCode::ACCEPTED, HeaderMap::new(), Body::empty());
        }
        let answers = hosted.exchange(&message).await.map_err(|_| gone())?;
        let mut out = HeaderMap::new();
        out.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
        out.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        let limits = ProxyLimits::default();
        let events = StdioEvents {
            id,
            redactor: hosted_redactor(state, &hosted),
            permit,
            server_id: server.id.clone(),
            idle: timeout.max(limits.sse_min_idle),
            limits,
        };
        build_response(StatusCode::OK, out, events.stream(answers))
    }

    /// The server a request may reach, and a concurrency slot for it.
    fn admit(&self, id: &str) -> Result<(McpServer, OwnedSemaphorePermit), ApiError> {
        let state = self.state;
        let server = self.authorize_and_load(id)?;
        let permit = state.drive.mcp.proxy_permit(&server.id).ok_or_else(|| {
            ApiError::hinted(
                StatusCode::TOO_MANY_REQUESTS,
                "mcp_proxy_busy",
                "this MCP server already has the most requests in flight it takes; retry shortly",
            )
        })?;
        Ok((server, permit))
    }

    /// Validate `id`, check token scope and revocation, and load the enabled HTTP
    /// server definition from `instance_db`.
    fn authorize_and_load(&self, id: &str) -> Result<McpServer, ApiError> {
        let ProxyCall { state, caller } = *self;
        if let Err(reason) = validate_server_id(id) {
            return Err(ApiError::new(StatusCode::BAD_REQUEST, reason));
        }
        if caller.server_id() != id {
            return Err(ApiError::hinted(
                StatusCode::FORBIDDEN,
                "mcp_proxy_server_mismatch",
                "MCP proxy token is not scoped to this server",
            ));
        }
        self.ensure_current()?;
        let Some(server) = state.drive.mcp.store().get(id) else {
            return Err(ApiError::hinted(
                StatusCode::NOT_FOUND,
                "mcp_server_not_found",
                "MCP server is not configured on this instance",
            ));
        };
        if server.generation != caller.generation() {
            return Err(ApiError::hinted(
                StatusCode::UNAUTHORIZED,
                "mcp_proxy_token_revoked",
                "the MCP server was removed and added again since this token was issued",
            ));
        }
        if !server.enabled {
            return Err(ApiError::hinted(
                StatusCode::FORBIDDEN,
                "mcp_server_disabled",
                "MCP server is currently disabled",
            ));
        }
        if !server.agents.is_empty()
            && (super::attach::is_shadowed_by_custom_acp(&state.drive.paths, caller.source(), caller.agent_id())
                || !server.agents.iter().any(|agent| agent == caller.agent_id()))
        {
            return Err(ApiError::hinted(
                StatusCode::FORBIDDEN,
                "mcp_proxy_agent_not_allowed",
                "this MCP server is not enabled for the session's agent",
            ));
        }
        Ok(server)
    }
}

/// A refusal with a stable `error` code.
fn refuse(status: StatusCode, error: &'static str, hint: &'static str) -> ApiError {
    ApiError::hinted(status, error, hint)
}

/// What a hosted process's output is redacted against: every stored
/// credential now, and the values it was started with.
fn hosted_redactor(state: &McpState, hosted: &Hosted) -> Arc<Redactor> {
    Arc::new(Redactor::snapshot_with(&state.drive.injections.host, hosted.secrets()))
}

/// A process just started, which only this request knows of until it
/// answers `initialize`: stopped unless kept, so a client that goes first
/// leaves nothing running.
struct Unclaimed(Option<Arc<Hosted>>);

impl Unclaimed {
    fn keep(mut self) {
        self.0 = None;
    }
}

impl Drop for Unclaimed {
    fn drop(&mut self) {
        if let Some(hosted) = self.0.take() {
            hosted.stop_in_background("its client went before it answered initialize, or it refused");
        }
    }
}

/// The response of `answers`, once it comes, if that is within `timeout`.
async fn last_within(mut answers: Answers, timeout: Duration) -> Option<Reply> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        match tokio::time::timeout_at(deadline, answers.recv()).await {
            Ok(Some(reply)) if reply.last => return Some(reply),
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => return None,
        }
    }
}

/// How what a hosted process says for one request goes to its client.
struct StdioEvents {
    /// The request's id, for an error response of the proxy's own.
    id: Value,
    redactor: Arc<Redactor>,
    permit: OwnedSemaphorePermit,
    server_id: String,
    /// How long the process may be quiet.
    idle: Duration,
    limits: ProxyLimits,
}

impl StdioEvents {
    /// `answers` as an event stream, each message redacted (a long one off
    /// the runtime): interim ones first, the response last. A process quiet
    /// for `idle`, a request open longer than the limits' duration, or more
    /// than their bytes, ends it with an error response; a client that goes
    /// away ends it at once, and gives the request up.
    fn stream(self, mut answers: Answers) -> Body {
        let (tx, out) = mpsc::channel::<Result<Bytes, std::io::Error>>(16);
        tokio::spawn(async move {
            let _permit = self.permit;
            let deadline = tokio::time::Instant::now() + self.limits.sse_max_duration;
            let fail = |message: &str| json!({"jsonrpc": "2.0", "id": self.id, "error": {"code": -32603, "message": message}}).to_string();
            let mut sent = 0usize;
            loop {
                let wait = self.idle.min(deadline.saturating_duration_since(tokio::time::Instant::now()));
                let next = tokio::select! {
                    () = tx.closed() => return,
                    next = tokio::time::timeout(wait, answers.recv()) => next,
                };
                let (text, last) = match next {
                    Ok(Some(reply)) => (reply.text, reply.last),
                    Ok(None) => return,
                    Err(_) => (fail("the MCP server did not answer in time"), true),
                };
                let data = redact_off_thread(&self.redactor, text, Redactor::redact_json).await;
                sent = sent.saturating_add(data.len());
                if sent > self.limits.max_response_bytes {
                    tracing::warn!(server_id = %self.server_id, "mcp proxy: a hosted MCP server's answer passed the size cap; stream ended");
                    let too_much = format!("event: message\ndata: {}\n\n", fail("the MCP server's answer is too large"));
                    let _ = tx.try_send(Ok(Bytes::from(too_much)));
                    return;
                }
                let event = format!("event: message\ndata: {data}\n\n");
                if !send_by(&tx, Ok(Bytes::from(event)), deadline, &self.server_id).await || last {
                    return;
                }
            }
        });
        let stream = stream::unfold(out, |mut out| async move { out.recv().await.map(|item| (item, out)) });
        Body::from_stream(stream)
    }
}

#[cfg(test)]
mod tests;
