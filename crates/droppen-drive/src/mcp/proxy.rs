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

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::stream;
use gotcha::axum::body::{Body, Bytes};
use gotcha::axum::http::header::{self, HeaderName, HeaderValue};
use gotcha::axum::http::{HeaderMap, Method, StatusCode};
use gotcha::axum::response::{IntoResponse, Response};
use gotcha::State;
use serde_json::{json, Value};
use tokio::sync::{mpsc, OwnedSemaphorePermit};

use droppen_base::text::clip;
use droppen_http::error::ApiError;
use droppen_http::extract::ApiPath;

use crate::mcp_io::is_event_stream;

use super::host::{Answers, HostError, Hosted, Reply, STDIO_START_TIMEOUT};
use super::redact::{redact_bounded, Redactor};
use super::routes::McpState;
use super::store::{validate_server_id, McpServer, McpTransport, MAX_HEADER_VALUE};
use super::token::{mint_token_with_secret_at, McpProxyCaller, TokenScope, DEFAULT_TOKEN_TTL};

/// Maximum `POST /api/mcp-proxy/{id}` request body size (16 MiB).
pub const MAX_PROXY_REQUEST_BYTES: usize = 16 * 1024 * 1024;
/// Maximum upstream response payload forwarded per request (16 MiB), applied
/// to both buffered JSON bodies and cumulative SSE bytes.
pub const MAX_PROXY_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum non-JSON upstream error snippet retained and redacted (4 KiB).
pub const MAX_PROXY_ERROR_BYTES: usize = 4 * 1024;
/// How far an error snippet is read past [`MAX_PROXY_ERROR_BYTES`], so a
/// stored value that starts inside the shown part is redacted whole.
const ERROR_SNIPPET_READ_BYTES: usize = MAX_PROXY_ERROR_BYTES + MAX_HEADER_VALUE;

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
/// Header name advertising the negotiated MCP protocol version.
const HEADER_MCP_PROTOCOL_VERSION: &str = "mcp-protocol-version";
/// Header name for SSE resumption on `GET`.
const HEADER_LAST_EVENT_ID: &str = "last-event-id";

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

/// What one proxied request goes upstream with: the server, the snapshot of
/// secrets its responses are redacted against, and its concurrency slot.
struct Upstream<'a> {
    http: &'a reqwest::Client,
    server: &'a McpServer,
    redactor: Arc<Redactor>,
    /// Held until the response is done, the SSE stream included.
    permit: Option<OwnedSemaphorePermit>,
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

/// How long a session teardown waits: the server's timeout, at most
/// [`PROXY_DELETE_TIMEOUT_SECS`].
fn delete_timeout(server: &McpServer) -> Duration {
    Duration::from_secs(u64::from(server.effective_timeout_secs().min(PROXY_DELETE_TIMEOUT_SECS)))
}

fn upstream<'a>(state: &'a McpState, server: &'a McpServer, permit: OwnedSemaphorePermit) -> Upstream<'a> {
    Upstream {
        http: state.drive.mcp.proxy_http_for(&server.url),
        server,
        redactor: Arc::new(Redactor::snapshot(&state.drive.injections.host)),
        permit: Some(permit),
    }
}

/// Forward one HTTP request upstream, injecting stored headers and redacting
/// all returned UTF-8 content and error diagnostics.
async fn forward_request(
    upstream: Upstream<'_>,
    method: Method,
    client_headers: &HeaderMap,
    body: Option<Bytes>,
    header_timeout: Duration,
    limits: ProxyLimits,
) -> Result<Response, ApiError> {
    let Upstream {
        http,
        server,
        redactor,
        permit,
    } = upstream;
    let started = Instant::now();
    let req_method = match method {
        Method::POST => reqwest::Method::POST,
        Method::DELETE => reqwest::Method::DELETE,
        Method::GET => reqwest::Method::GET,
        _ => return Err(ApiError::new(StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed")),
    };

    let mut req = http.request(req_method, &server.url);
    req = apply_request_headers(req, &method, client_headers, server)?;
    if let Some(bytes) = body {
        req = req.body(bytes);
    }

    let upstream = match tokio::time::timeout(header_timeout, req.send()).await {
        Ok(Ok(response)) => response,
        Ok(Err(error)) => {
            let safe = redactor.redact(&error.without_url().to_string());
            tracing::warn!(
                server_id = %server.id,
                method = %method,
                elapsed_ms = started.elapsed().as_millis() as u64,
                "mcp proxy upstream request failed"
            );
            return Err(ApiError::new(
                StatusCode::BAD_GATEWAY,
                format!("upstream MCP server \"{}\" unreachable: {}", server.id, clip(&safe, 256)),
            ));
        }
        Err(_) => {
            tracing::warn!(
                server_id = %server.id,
                method = %method,
                elapsed_ms = started.elapsed().as_millis() as u64,
                "mcp proxy upstream request timed out"
            );
            return Err(ApiError::new(
                StatusCode::GATEWAY_TIMEOUT,
                format!("upstream MCP server \"{}\" timed out", server.id),
            ));
        }
    };

    let status = StatusCode::from_u16(upstream.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    tracing::debug!(
        server_id = %server.id,
        method = %method,
        status = status.as_u16(),
        elapsed_ms = started.elapsed().as_millis() as u64,
        "mcp proxy upstream responded"
    );

    // Redirects are never followed (`Policy::none()`): never forward Location.
    if status.is_redirection() {
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            format!(
                "upstream MCP server \"{}\" returned redirect HTTP {}; redirects are not followed",
                server.id,
                status.as_u16()
            ),
        ));
    }

    // The upstream refused the stored credentials: a 401 here would read as
    // the client's own token being refused.
    if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
        let detail = read_error_snippet(upstream, header_timeout.min(Duration::from_secs(5)), &redactor).await;
        let answer = serde_json::json!({
            "error": "upstream_auth_failed",
            "hint": format!("upstream MCP server \"{}\" refused the stored credentials (HTTP {})", server.id, status.as_u16()),
            "detail": detail,
        });
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(UPSTREAM_STATUS_HEADER, HeaderValue::from(status.as_u16()));
        return build_response(StatusCode::BAD_GATEWAY, headers, Body::from(answer.to_string()));
    }

    let content_type = upstream
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let forwarded_headers = filter_response_headers(upstream.headers());

    if status == StatusCode::ACCEPTED || status == StatusCode::NO_CONTENT {
        return build_response(status, forwarded_headers, Body::empty());
    }

    if status.is_success() && is_event_stream(&content_type) {
        let idle_timeout = header_timeout.max(limits.sse_min_idle);
        let stream_body = stream_redacted_sse(
            upstream,
            redactor,
            permit,
            server.id.clone(),
            idle_timeout,
            limits.sse_max_duration,
            limits.max_response_bytes,
        );
        return build_response(status, forwarded_headers, stream_body);
    }

    if status.is_success() || is_json(&content_type) {
        let raw = read_bounded_body(upstream, header_timeout, limits.max_response_bytes, &server.id).await?;
        let text = String::from_utf8_lossy(&raw).into_owned();
        let redacted = redact_off_thread(&redactor, text, Redactor::redact_json).await;
        return build_response(status, forwarded_headers, Body::from(redacted));
    }

    // Non-JSON 4xx / 5xx diagnostic: a bounded snippet, redacted, then clipped.
    let snippet = read_error_snippet(upstream, header_timeout.min(Duration::from_secs(5)), &redactor).await;
    let mut err_headers = forwarded_headers;
    err_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    build_response(status, err_headers, Body::from(snippet))
}

/// Apply allowlisted MCP client headers, then the configured upstream headers
/// from `instance_db`. The two never name the same header: a stored header may
/// not be one of the protocol headers taken from the client (PR1's
/// `DENIED_HEADERS`), and the client's `Authorization` and cookies are never
/// taken at all.
fn apply_request_headers(

    mut req: reqwest::RequestBuilder,
    method: &Method,
    client_headers: &HeaderMap,
    server: &McpServer,
) -> Result<reqwest::RequestBuilder, ApiError> {
    if *method == Method::POST {
        let ct = safe_client_header(client_headers, header::CONTENT_TYPE.as_str())
            .unwrap_or("application/json");
        let accept = safe_client_header(client_headers, header::ACCEPT.as_str())
            .unwrap_or("application/json, text/event-stream");
        req = req.header(reqwest::header::CONTENT_TYPE, ct);
        req = req.header(reqwest::header::ACCEPT, accept);
    } else if *method == Method::GET {
        let accept = safe_client_header(client_headers, header::ACCEPT.as_str())
            .unwrap_or("text/event-stream");
        req = req.header(reqwest::header::ACCEPT, accept);
        if let Some(last_id) = safe_client_header(client_headers, HEADER_LAST_EVENT_ID) {
            req = req.header(HEADER_LAST_EVENT_ID, last_id);
        }
    }

    if let Some(sid) = safe_client_header(client_headers, HEADER_MCP_SESSION_ID) {
        req = req.header(HEADER_MCP_SESSION_ID, sid);
    }
    if let Some(ver) = safe_client_header(client_headers, HEADER_MCP_PROTOCOL_VERSION) {
        req = req.header(HEADER_MCP_PROTOCOL_VERSION, ver);
    }

    // Inject stored credentials from `instance_db`; never inherited from client.
    for hdr in &server.headers {
        let name = reqwest::header::HeaderName::from_bytes(hdr.name.as_bytes())
            .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "invalid_stored_header"))?;
        let value = reqwest::header::HeaderValue::from_str(&hdr.value)
            .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "invalid_stored_header"))?;
        req = req.header(name, value);
    }

    Ok(req)
}

/// Read an allowlisted ASCII header value from client headers, rejecting CR/LF
/// or overly long values.
fn safe_client_header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let val = headers.get(name)?.to_str().ok()?.trim();
    if val.is_empty() || val.len() > 2048 || val.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
        return None;
    }
    Some(val)
}

/// Copy only allowlisted MCP response headers from upstream.
fn filter_response_headers(upstream: &reqwest::header::HeaderMap) -> HeaderMap {
    let mut out = HeaderMap::new();
    for name in [
        "content-type",
        HEADER_MCP_SESSION_ID,
        HEADER_MCP_PROTOCOL_VERSION,
        "cache-control",
    ] {
        if let Some(val) = upstream.get(name) {
            if let Ok(text) = val.to_str() {
                if !text.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
                    if let (Ok(hn), Ok(hv)) = (HeaderName::from_bytes(name.as_bytes()), HeaderValue::from_str(text)) {
                        out.insert(hn, hv);
                    }
                }
            }
        }
    }
    out
}

fn is_json(content_type: &str) -> bool {
    content_type.split(';').next().is_some_and(|media| {
        let m = media.trim();
        m.eq_ignore_ascii_case("application/json") || m.to_ascii_lowercase().ends_with("+json")
    })
}

fn build_response(status: StatusCode, headers: HeaderMap, body: Body) -> Result<Response, ApiError> {
    let mut builder = Response::builder().status(status);
    for (name, value) in &headers {
        builder = builder.header(name, value);
    }
    builder
        .body(body)
        .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "response_build_failed"))
}

/// Read an upstream body up to `max_bytes` within `timeout`. Returns `502` if
/// the response exceeds `max_bytes` or errors mid-transfer, and `504` on timeout.
async fn read_bounded_body(
    response: reqwest::Response,
    timeout: Duration,
    max_bytes: usize,
    server_id: &str,
) -> Result<Vec<u8>, ApiError> {
    use crate::mcp_io::{BodyLimit, BoundedBodyError};
    crate::mcp_io::read_bounded_body(response, tokio::time::Instant::now() + timeout, max_bytes, BodyLimit::Reject)
        .await
        .map(|(buf, _)| buf)
        .map_err(|err| match err {
            BoundedBodyError::Timeout { .. } => ApiError::new(
                StatusCode::GATEWAY_TIMEOUT,
                format!("upstream MCP server \"{server_id}\" timed out reading response"),
            ),
            BoundedBodyError::Transport { .. } => ApiError::new(
                StatusCode::BAD_GATEWAY,
                format!("upstream MCP server \"{server_id}\" closed connection mid-response"),
            ),
            BoundedBodyError::TooLarge => ApiError::new(
                StatusCode::BAD_GATEWAY,
                format!("upstream MCP server \"{server_id}\" response exceeded {max_bytes} byte limit"),
            ),
        })
}

/// Best-effort bounded read of an upstream error body: read past the shown
/// bound, redacted against `redactor`, then clipped to [`MAX_PROXY_ERROR_BYTES`].
async fn read_error_snippet(response: reqwest::Response, timeout: Duration, redactor: &Redactor) -> String {
    use crate::mcp_io::{BodyLimit, BoundedBodyError};
    let (buf, truncated) = match crate::mcp_io::read_bounded_body(
        response,
        tokio::time::Instant::now() + timeout,
        ERROR_SNIPPET_READ_BYTES,
        BodyLimit::Truncate,
    )
    .await
    {
        Ok(res) => res,
        Err(BoundedBodyError::Timeout { partial } | BoundedBodyError::Transport { partial, .. }) => (partial, false),
        Err(BoundedBodyError::TooLarge) => (Vec::new(), true),
    };
    clip(&redact_bounded(&buf, truncated, |text| redactor.redact_json(text)), MAX_PROXY_ERROR_BYTES)
}

/// Stream an upstream `text/event-stream` response line-by-line with zero
/// full-response buffering, redacting every line against `redactor` so
/// secrets split across TCP chunk boundaries cannot leak. `permit` is held
/// until the stream ends, which `max_duration` bounds even for a client that
/// stays connected but stops reading: a send waits no longer than that.
fn stream_redacted_sse(
    mut response: reqwest::Response,
    redactor: Arc<Redactor>,
    permit: Option<OwnedSemaphorePermit>,
    server_id: String,
    idle_timeout: Duration,
    max_duration: Duration,
    max_bytes: usize,
) -> Body {
    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(16);
    tokio::spawn(async move {
        let _permit = permit;
        let stream_deadline = tokio::time::Instant::now() + max_duration;
        let mut total_bytes: usize = 0;
        let mut line_buf: Vec<u8> = Vec::new();

        loop {
            let Some(until_max) = stream_deadline.checked_duration_since(tokio::time::Instant::now()) else {
                tracing::warn!(server_id = %server_id, "mcp proxy SSE stream reached max duration");
                let _ = tx.try_send(Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "SSE max duration")));
                return;
            };
            let wait = idle_timeout.min(until_max);
            // A client that went away ends the stream at once, upstream
            // connection and concurrency slot with it.
            let next = tokio::select! {
                () = tx.closed() => return,
                next = tokio::time::timeout(wait, response.chunk()) => next,
            };
            let chunk = match next {
                Ok(Ok(Some(chunk))) => chunk,
                Ok(Ok(None)) => {
                    if !line_buf.is_empty() {
                        let text = String::from_utf8_lossy(&line_buf).into_owned();
                        let redacted = redact_off_thread(&redactor, text, Redactor::redact_sse).await;
                        send_by(&tx, Ok(Bytes::from(redacted)), stream_deadline, &server_id).await;
                    }
                    return;
                }
                Ok(Err(_)) => {
                    let _ = tx.try_send(Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "upstream SSE stream error",
                    )));
                    return;
                }
                Err(_) => {
                    tracing::warn!(server_id = %server_id, "mcp proxy SSE stream idle timeout");
                    let _ = tx.try_send(Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "SSE idle timeout")));
                    return;
                }
            };

            total_bytes = total_bytes.saturating_add(chunk.len());
            if total_bytes > max_bytes {
                tracing::warn!(server_id = %server_id, max_bytes, "mcp proxy SSE stream exceeded size limit");
                let _ = tx.try_send(Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "SSE response exceeded size limit",
                )));
                return;
            }

            line_buf.extend_from_slice(&chunk);
            // Flush every complete `\n`-delimited line immediately so events
            // stream incrementally without buffering the whole response.
            if let Some(last_nl) = line_buf.iter().rposition(|&b| b == b'\n') {
                let complete = line_buf.drain(..=last_nl).collect::<Vec<u8>>();
                let text = String::from_utf8_lossy(&complete).into_owned();
                let redacted = redact_off_thread(&redactor, text, Redactor::redact_sse).await;
                if !send_by(&tx, Ok(Bytes::from(redacted)), stream_deadline, &server_id).await {
                    return;
                }
            }
        }
    });

    let stream = stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|item| (item, rx)) });
    Body::from_stream(stream)
}

/// Text at least this long is redacted on a blocking thread rather than on a
/// runtime worker, which 32 large answers at once could otherwise hold.
const REDACT_OFF_THREAD_BYTES: usize = 256 * 1024;

/// `redact` applied to `text`, on a blocking thread when `text` is long.
async fn redact_off_thread(redactor: &Arc<Redactor>, text: String, redact: fn(&Redactor, &str) -> String) -> String {
    if text.len() < REDACT_OFF_THREAD_BYTES {
        return redact(redactor, &text);
    }
    let redactor = Arc::clone(redactor);
    // A redaction that panicked shows nothing rather than the text.
    tokio::task::spawn_blocking(move || redact(&redactor, &text)).await.unwrap_or_default()
}

/// Hand `item` to the client's side of an SSE stream, waiting for room no
/// later than `deadline`. Whether the stream goes on: `false` once the client
/// went away or stopped reading. (The ends of a stream are `try_send`: a
/// client that is not reading has no use for why it ended.)
async fn send_by(
    tx: &mpsc::Sender<Result<Bytes, std::io::Error>>,
    item: Result<Bytes, std::io::Error>,
    deadline: tokio::time::Instant,
    server_id: &str,
) -> bool {
    match tokio::time::timeout_at(deadline, tx.send(item)).await {
        Ok(sent) => sent.is_ok(),
        Err(_) => {
            tracing::warn!(server_id = %server_id, "mcp proxy SSE client stopped reading; stream ended at its max duration");
            false
        }
    }
}

#[cfg(test)]
mod tests;
