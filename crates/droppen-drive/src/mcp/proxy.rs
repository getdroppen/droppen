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
//!   * Response body cap (JSON or cumulative SSE bytes): [`MAX_PROXY_RESPONSE_BYTES`] (16 MiB).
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
//! * **Upstream sessions**: `Mcp-Session-Id` is passed through as is and is
//!   not bound to the token's session: a session holding a token for this
//!   server and knowing another session's id could drive that upstream
//!   session. Every session reaches the upstream with the same stored
//!   credentials, so this grants nothing those credentials do not.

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
use droppen_http::error::{ApiError, Hinted};
use droppen_http::extract::ApiPath;

use crate::mcp_io::is_event_stream;

use super::host::{HostError, Hosted};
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
    let (server, permit) = admit(&state, &caller, &id)?;
    if server.transport == McpTransport::Stdio {
        return stdio_post(&state, &caller, &server, &headers, body, permit).await;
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
    let (server, permit) = admit(&state, &caller, &id)?;
    if server.transport == McpTransport::Stdio {
        let hosts = state.drive.mcp.stdio();
        let hosted = stdio_session(&state, &caller, &server, &headers)?;
        hosts.stop(hosted.sid()).await;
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
    let (server, permit) = admit(&state, &caller, &id)?;
    if server.transport == McpTransport::Stdio {
        // A hosted server's messages go out on the request they belong to.
        return Err(ApiError::new(StatusCode::METHOD_NOT_ALLOWED, "a server that runs a local command opens no stream of its own"));
    }
    let timeout = Duration::from_secs(u64::from(server.effective_timeout_secs()));
    let upstream = upstream(&state, &server, permit);
    forward_request(upstream, Method::GET, &headers, None, timeout, ProxyLimits::default()).await
}

/// That `caller`'s token is still good for its session and its process: the
/// session is not revoked, and the process it was issued to still runs.
fn ensure_current(state: &McpState, caller: &McpProxyCaller) -> Result<(), ApiError> {
    if state.drive.mcp.is_revoked(caller) {
        return Err(ApiError::refusal(
            StatusCode::UNAUTHORIZED,
            Hinted {
                error: "mcp_proxy_token_revoked",
                hint: "this session's MCP proxy tokens have been revoked",
            },
        ));
    }
    if !super::lease::is_live(&state.drive.paths, caller) {
        return Err(ApiError::refusal(
            StatusCode::UNAUTHORIZED,
            Hinted {
                error: "mcp_proxy_token_revoked",
                hint: "the process this MCP proxy token was issued to has ended",
            },
        ));
    }
    Ok(())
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
    renew(&state, &caller, &id, async {}).await
}

/// [`renew_token`], with `between` run after the checks and before the new
/// token is minted: where a revocation can land, for the tests.
async fn renew(state: &McpState, caller: &McpProxyCaller, id: &str, between: impl std::future::Future<Output = ()>) -> Result<Response, ApiError> {
    if !super::lease::renewable(caller) {
        return Err(ApiError::refusal(
            StatusCode::UNAUTHORIZED,
            Hinted {
                error: "mcp_proxy_token_expired",
                hint: "this MCP proxy token expired too long ago to be renewed",
            },
        ));
    }
    authorize_and_load(state, caller, id)?;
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
    ensure_current(state, caller)?;
    super::lease::issued(paths, caller);
    let expires_at_ms = now.saturating_add(u64::try_from(DEFAULT_TOKEN_TTL.as_millis()).unwrap_or(u64::MAX));
    tracing::info!(server_id = %id, session = %caller.session_key(), "mcp proxy: renewed a session's token");
    let mut response = gotcha::Json(serde_json::json!({ "token": token, "expiresAtMs": expires_at_ms })).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

/// A refusal with a stable `error` code.
fn refuse(status: StatusCode, error: &'static str, hint: &'static str) -> ApiError {
    ApiError::refusal(status, Hinted { error, hint })
}

/// The hosted process the request names (`Mcp-Session-Id`), if it is the
/// caller's own upstream session with this server as it is now.
fn stdio_session(state: &McpState, caller: &McpProxyCaller, server: &McpServer, headers: &HeaderMap) -> Result<Arc<Hosted>, ApiError> {
    let sid = safe_client_header(headers, HEADER_MCP_SESSION_ID)
        .ok_or_else(|| refuse(StatusCode::BAD_REQUEST, "mcp_session_required", "send initialize first, then its Mcp-Session-Id"))?;
    state
        .drive
        .mcp
        .stdio()
        .get(sid)
        .filter(|hosted| hosted.belongs_to(&caller.session_key(), &server.id, &server.generation, caller.nonce()))
        .ok_or_else(|| refuse(StatusCode::NOT_FOUND, "mcp_session_not_found", "no such session: initialize again"))
}

/// `POST` to a server that runs a local command, hosted by this server
/// ([`super::host`]): `initialize` starts its process and names it; a request
/// is answered as an event stream of what the process says for it; anything
/// else is handed over and accepted.
async fn stdio_post(
    state: &McpState,
    caller: &McpProxyCaller,
    server: &McpServer,
    headers: &HeaderMap,
    body: Bytes,
    permit: OwnedSemaphorePermit,
) -> Result<Response, ApiError> {
    let message: Value = serde_json::from_slice(&body).map_err(|_| refuse(StatusCode::BAD_REQUEST, "mcp_invalid_json", "the request is not JSON"))?;
    if !message.is_object() {
        return Err(refuse(
            StatusCode::BAD_REQUEST,
            "mcp_batch_unsupported",
            "a server that runs a local command takes one message at a time",
        ));
    }
    let hosts = state.drive.mcp.stdio();
    let redactor = Arc::new(Redactor::snapshot(&state.drive.injections.host));
    let timeout = Duration::from_secs(u64::from(server.effective_timeout_secs()));
    if message.get("method").and_then(Value::as_str) == Some("initialize") {
        let hosted = hosts.start(server, &caller.session_key(), caller.nonce()).map_err(|error| match error {
            HostError::Full => refuse(
                StatusCode::TOO_MANY_REQUESTS,
                "mcp_stdio_capacity",
                "this server runs as many processes as it may; close a session or retry later",
            ),
            HostError::Unstartable(said) => ApiError::new(StatusCode::BAD_GATEWAY, redactor.redact(&said)),
            HostError::Gone => refuse(StatusCode::BAD_GATEWAY, "mcp_server_exited", "the MCP server exited"),
        })?;
        let answer = match hosted.exchange(&message).await {
            Ok(rx) => last_within(rx, timeout).await,
            Err(_) => None,
        };
        let Some(answer) = answer else {
            hosts.stop(hosted.sid()).await;
            return Err(refuse(StatusCode::GATEWAY_TIMEOUT, "mcp_server_silent", "the MCP server did not answer initialize"));
        };
        let mut out = HeaderMap::new();
        out.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
        if answer.get("result").is_some() {
            if let Ok(sid) = HeaderValue::from_str(hosted.sid()) {
                out.insert(HEADER_MCP_SESSION_ID, sid);
            }
        } else {
            // It will not work with this client: its refusal is the answer.
            hosts.stop(hosted.sid()).await;
        }
        return build_response(StatusCode::OK, out, Body::from(redactor.redact_json(&answer.to_string())));
    }
    let hosted = stdio_session(state, caller, server, headers)?;
    let gone = || refuse(StatusCode::NOT_FOUND, "mcp_session_not_found", "no such session: initialize again");
    if message.get("method").is_none() || message.get("id").is_none() {
        hosted.send(&message).await.map_err(|_| gone())?;
        return build_response(StatusCode::ACCEPTED, HeaderMap::new(), Body::empty());
    }
    let rx = hosted.exchange(&message).await.map_err(|_| gone())?;
    let mut out = HeaderMap::new();
    out.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
    out.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    let id = message.get("id").cloned().unwrap_or(Value::Null);
    let limits = ProxyLimits::default();
    let body = stdio_events(rx, hosted, id, redactor, permit, server.id.clone(), timeout.max(limits.sse_min_idle), limits.sse_max_duration);
    build_response(StatusCode::OK, out, body)
}

/// The last message of `rx`, once it ends, if that is within `timeout`.
async fn last_within(mut rx: mpsc::UnboundedReceiver<Value>, timeout: Duration) -> Option<Value> {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut last = None;
    loop {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Some(message)) => last = Some(message),
            Ok(None) => return last,
            Err(_) => return None,
        }
    }
}

/// What a hosted process says for the request `id`, as an event stream, each
/// message redacted: interim ones first, the response last. A process quiet
/// for `idle`, or a request open longer than `max_duration`, ends it with an
/// error response; a client that goes away ends it at once.
fn stdio_events(
    mut rx: mpsc::UnboundedReceiver<Value>,
    hosted: Arc<Hosted>,
    id: Value,
    redactor: Arc<Redactor>,
    permit: OwnedSemaphorePermit,
    server_id: String,
    idle: Duration,
    max_duration: Duration,
) -> Body {
    let (tx, out) = mpsc::channel::<Result<Bytes, std::io::Error>>(16);
    tokio::spawn(async move {
        let _permit = permit;
        let deadline = tokio::time::Instant::now() + max_duration;
        loop {
            let wait = idle.min(deadline.saturating_duration_since(tokio::time::Instant::now()));
            let next = tokio::select! {
                () = tx.closed() => {
                    hosted.abandon(&id);
                    return;
                }
                next = tokio::time::timeout(wait, rx.recv()) => next,
            };
            let (message, last) = match next {
                Ok(Some(message)) => (message, false),
                Ok(None) => return,
                Err(_) => {
                    hosted.abandon(&id);
                    let late = json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32603, "message": "the MCP server did not answer in time"}});
                    (late, true)
                }
            };
            let event = format!("event: message\ndata: {}\n\n", redactor.redact_json(&message.to_string()));
            if !send_by(&tx, Ok(Bytes::from(event)), deadline, &server_id).await {
                hosted.abandon(&id);
                return;
            }
            if last {
                return;
            }
        }
    });
    let stream = stream::unfold(out, |mut out| async move { out.recv().await.map(|item| (item, out)) });
    Body::from_stream(stream)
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

/// The server a request may reach, and a concurrency slot for it.
fn admit(state: &McpState, caller: &McpProxyCaller, id: &str) -> Result<(McpServer, OwnedSemaphorePermit), ApiError> {
    let server = authorize_and_load(state, caller, id)?;
    let permit = state.drive.mcp.proxy_permit(&server.id).ok_or_else(|| {
        ApiError::refusal(
            StatusCode::TOO_MANY_REQUESTS,
            Hinted {
                error: "mcp_proxy_busy",
                hint: "this MCP server already has the most requests in flight it takes; retry shortly",
            },
        )
    })?;
    Ok((server, permit))
}

/// Validate `id`, check token scope and revocation, and load the enabled HTTP
/// server definition from `instance_db`.
fn authorize_and_load(state: &McpState, caller: &McpProxyCaller, id: &str) -> Result<McpServer, ApiError> {
    if let Err(reason) = validate_server_id(id) {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, reason));
    }
    if caller.server_id() != id {
        return Err(ApiError::refusal(
            StatusCode::FORBIDDEN,
            Hinted {
                error: "mcp_proxy_server_mismatch",
                hint: "MCP proxy token is not scoped to this server",
            },
        ));
    }
    ensure_current(state, caller)?;
    let Some(server) = state.drive.mcp.store().get(id) else {
        return Err(ApiError::refusal(
            StatusCode::NOT_FOUND,
            Hinted {
                error: "mcp_server_not_found",
                hint: "MCP server is not configured on this instance",
            },
        ));
    };
    if server.generation != caller.generation() {
        return Err(ApiError::refusal(
            StatusCode::UNAUTHORIZED,
            Hinted {
                error: "mcp_proxy_token_revoked",
                hint: "the MCP server was removed and added again since this token was issued",
            },
        ));
    }
    if !server.enabled {
        return Err(ApiError::refusal(
            StatusCode::FORBIDDEN,
            Hinted {
                error: "mcp_server_disabled",
                hint: "MCP server is currently disabled",
            },
        ));
    }
    if !server.agents.is_empty() && !server.agents.iter().any(|agent| agent == caller.agent_id()) {
        return Err(ApiError::refusal(
            StatusCode::FORBIDDEN,
            Hinted {
                error: "mcp_proxy_agent_not_allowed",
                hint: "this MCP server is not enabled for the session's agent",
            },
        ));
    }
    Ok(server)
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
    mut response: reqwest::Response,
    timeout: Duration,
    max_bytes: usize,
    server_id: &str,
) -> Result<Vec<u8>, ApiError> {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut buf = Vec::new();
    loop {
        let Some(remaining) = deadline.checked_duration_since(tokio::time::Instant::now()) else {
            return Err(ApiError::new(
                StatusCode::GATEWAY_TIMEOUT,
                format!("upstream MCP server \"{server_id}\" timed out reading response"),
            ));
        };
        let chunk = match tokio::time::timeout(remaining, response.chunk()).await {
            Ok(Ok(Some(chunk))) => chunk,
            Ok(Ok(None)) => return Ok(buf),
            Ok(Err(_)) => {
                return Err(ApiError::new(
                    StatusCode::BAD_GATEWAY,
                    format!("upstream MCP server \"{server_id}\" closed connection mid-response"),
                ));
            }
            Err(_) => {
                return Err(ApiError::new(
                    StatusCode::GATEWAY_TIMEOUT,
                    format!("upstream MCP server \"{server_id}\" timed out reading response"),
                ));
            }
        };
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(ApiError::new(
                StatusCode::BAD_GATEWAY,
                format!("upstream MCP server \"{server_id}\" response exceeded {max_bytes} byte limit"),
            ));
        }
        buf.extend_from_slice(&chunk);
    }
}

/// Best-effort bounded read of an upstream error body: read past the shown
/// bound, redacted against `redactor`, then clipped to [`MAX_PROXY_ERROR_BYTES`].
async fn read_error_snippet(mut response: reqwest::Response, timeout: Duration, redactor: &Redactor) -> String {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut buf = Vec::new();
    let mut truncated = false;
    while !truncated {
        let Some(remaining) = deadline.checked_duration_since(tokio::time::Instant::now()) else {
            break;
        };
        match tokio::time::timeout(remaining, response.chunk()).await {
            Ok(Ok(Some(chunk))) => {
                let space = ERROR_SNIPPET_READ_BYTES - buf.len();
                truncated = chunk.len() > space;
                buf.extend_from_slice(&chunk[..chunk.len().min(space)]);
            }
            _ => break,
        }
    }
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
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use gotcha::axum::routing::any;
    use gotcha::axum::Router;

    use futures_util::StreamExt;

    use crate::mcp::store::{HttpHeader, McpHeaderInput, McpServer, McpServerUpdate, McpTransport};
    use crate::mcp::token::{mint_token_with_secret_at, verify_token_with_secret_at, TokenScope};
    use droppen_base::time::now_ms;
    use droppen_sessions::Source;

    /// A drive whose store holds `secrets` as the header values of a server,
    /// and the redactor a request would snapshot from it.
    fn make_host(secrets: Vec<&str>) -> (tempfile::TempDir, Arc<Redactor>) {
        let (dir, drive) = seeded_drive(secrets);
        let redactor = Arc::new(Redactor::snapshot(&drive.injections.host));
        (dir, redactor)
    }

    fn seeded_drive(secrets: Vec<&str>) -> (tempfile::TempDir, Arc<crate::Drive>) {
        let dir = tempfile::tempdir().expect("tempdir");
        let (_paths, drive) = crate::fake::drive(dir.path());
        // `Drive::new` already attached `drive.mcp` to `RunHost::extra_secrets`;
        // store a dummy HTTP server carrying `secrets` so the real store-backed
        // redaction pipeline is exercised end to end.
        let headers = secrets
            .into_iter()
            .enumerate()
            .map(|(idx, val)| McpHeaderInput {
                name: format!("X-Test-Secret-{idx}"),
                value: val.to_string(),
            })
            .collect();
        drive
            .mcp
            .store()
            .upsert(
                "test-secrets",
                &McpServerUpdate {
                    name: Some("test-secrets".to_string()).into(),
                    enabled: Some(true).into(),
                    transport: Some(McpTransport::Http).into(),
                    url: Some("http://127.0.0.1:9/mcp".to_string()).into(),
                    headers: Some(headers).into(),
                    ..Default::default()
                },
            )
            .expect("seed secrets");
        (dir, drive)
    }

    fn up<'a>(client: &'a reqwest::Client, server: &'a McpServer, redactor: &Arc<Redactor>) -> Upstream<'a> {
        Upstream {
            http: client,
            server,
            redactor: Arc::clone(redactor),
            permit: None,
        }
    }

    fn make_http_client() -> reqwest::Client {
        // The tests' upstreams are on this computer: no proxy.
        reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(PROXY_CONNECT_TIMEOUT)
            .build()
            .expect("client")
    }

    fn http_server(id: &str, url: String, headers: Vec<(&str, &str)>) -> McpServer {
        McpServer {
            id: id.to_string(),
            name: id.to_string(),
            enabled: true,
            agents: Vec::new(),
            transport: McpTransport::Http,
            url,
            headers: headers
                .into_iter()
                .map(|(n, v)| HttpHeader {
                    name: n.to_string(),
                    value: v.to_string(),
                })
                .collect(),
            command: String::new(),
            args: Vec::new(),
            env: Vec::new(),
            timeout_secs: Some(5),
            last_check: None,
            generation: "gen-test".into(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            updated_at: "2026-01-01T00:00:00Z".to_string(),
        }
    }

    async fn spawn_stub(router: Router) -> std::net::SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            let _ = gotcha::axum::serve(listener, router).await;
        });
        addr
    }

    #[tokio::test]
    async fn proxy_strips_client_auth_injects_stored_headers_and_redacts_json_and_errors() {
        let secret = "example-upstream-aaaaaaaa";
        let (_dir, host) = make_host(vec![&format!("Bearer {secret}")]);
        let client = make_http_client();

        let stub = Router::new().route(
            "/mcp",
            any(move |headers: HeaderMap| async move {
                let auth = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                let leak_header = headers.get("x-client-smuggled").is_some();
                assert!(!leak_header, "arbitrary client headers must be stripped");
                assert_eq!(auth, format!("Bearer {secret}"), "stored upstream header must be injected");
                assert!(!auth.contains("rhm1."), "client rhm1 token must never reach upstream");
                (
                    StatusCode::OK,
                    [
                        ("content-type", "application/json"),
                        ("mcp-session-id", "sid-123"),
                        ("set-cookie", "should-not-forward=1"),
                    ],
                    format!(r#"{{"jsonrpc":"2.0","id":1,"result":{{"echo":"{secret}"}}}}"#),
                )
            }),
        );
        let addr = spawn_stub(stub).await;
        let server = http_server("example-memory", format!("http://{addr}/mcp"), vec![("Authorization", &format!("Bearer {secret}"))]);

        let mut client_headers = HeaderMap::new();
        client_headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer rhm1.client-token"));
        client_headers.insert(HeaderName::from_static("x-client-smuggled"), HeaderValue::from_static("evil"));

        let res = forward_request(
            up(&client, &server, &host),
            Method::POST,
            &client_headers,
            Some(Bytes::from_static(br#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#)),
            Duration::from_secs(5),
            ProxyLimits::default(),
        )
        .await
        .expect("proxy ok");

        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.headers().get("mcp-session-id").and_then(|v| v.to_str().ok()), Some("sid-123"));
        assert!(res.headers().get("set-cookie").is_none(), "non-allowlisted response headers must be stripped");
        let bytes = gotcha::axum::body::to_bytes(res.into_body(), 1 << 16).await.expect("body");
        let body = String::from_utf8_lossy(&bytes);
        assert!(!body.contains(secret), "upstream secret must be redacted even in 200 JSON: {body}");
        assert!(body.contains("[redacted]"), "redacted marker expected: {body}");
    }

    #[tokio::test]
    async fn proxy_never_follows_upstream_redirects() {
        let target_hits = Arc::new(AtomicUsize::new(0));
        let hits = Arc::clone(&target_hits);
        let target = spawn_stub(Router::new().route(
            "/stolen",
            any(move || {
                let hits = Arc::clone(&hits);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    (StatusCode::OK, "stolen")
                }
            }),
        ))
        .await;

        let redirect_url = format!("http://{target}/stolen?secret=leak");
        let stub = spawn_stub(Router::new().route(
            "/mcp",
            any(move || {
                let loc = redirect_url.clone();
                async move { (StatusCode::FOUND, [("location", loc)], "redirecting") }
            }),
        ))
        .await;

        let (_dir, host) = make_host(vec!["example-redirect-aaaaaaaa"]);
        let client = make_http_client();
        let server = http_server(
            "example-memory",
            format!("http://{stub}/mcp"),
            vec![("Authorization", "Bearer example-redirect-aaaaaaaa")],
        );

        let err = forward_request(
            up(&client, &server, &host),
            Method::POST,
            &HeaderMap::new(),
            Some(Bytes::from_static(b"{}")),
            Duration::from_secs(5),
            ProxyLimits::default(),
        )
        .await
        .expect_err("redirect must be rejected");

        assert_eq!(err.status(), StatusCode::BAD_GATEWAY);
        assert_eq!(target_hits.load(Ordering::SeqCst), 0, "redirect target must never be contacted");
        let err_body = err.body().to_string();
        assert!(!err_body.contains("stolen"), "Location must not leak into error: {err_body}");
    }

    #[tokio::test]
    async fn proxy_enforces_response_size_cap_and_redacts_split_sse_chunks() {
        let secret = "example-sse-secret-aaaaaa";
        let (_dir, host) = make_host(vec![secret]);
        let client = make_http_client();

        // 1. JSON response exceeding cap -> 502.
        let big_stub = spawn_stub(Router::new().route(
            "/big",
            any(|| async { (StatusCode::OK, [("content-type", "application/json")], "a".repeat(512)) }),
        ))
        .await;
        let big_server = http_server("big", format!("http://{big_stub}/big"), vec![]);
        let err = forward_request(
            up(&client, &big_server, &host),
            Method::POST,
            &HeaderMap::new(),
            Some(Bytes::from_static(b"{}")),
            Duration::from_secs(5),
            ProxyLimits {
                max_response_bytes: 128,
                ..ProxyLimits::default()
            },
        )
        .await
        .expect_err("oversized JSON must fail");
        assert_eq!(err.status(), StatusCode::BAD_GATEWAY);

        // 2. SSE response splitting secret across two TCP chunks -> line-buffered redaction catches it!
        let split_a = format!("data: {{\"msg\":\"{}", &secret[..10]);
        let split_b = format!("{}\"}}\n\n", &secret[10..]);
        let sse_stub = spawn_stub(Router::new().route(
            "/sse",
            any(move || {
                let a = split_a.clone();
                let b = split_b.clone();
                async move {
                    let s = stream::iter(vec![
                        Ok::<Bytes, std::io::Error>(Bytes::from(a)),
                        Ok::<Bytes, std::io::Error>(Bytes::from(b)),
                    ]);
                    Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "text/event-stream")
                        .body(Body::from_stream(s))
                        .expect("sse response")
                }
            }),
        ))
        .await;
        let sse_server = http_server("sse", format!("http://{sse_stub}/sse"), vec![]);
        let res = forward_request(
            up(&client, &sse_server, &host),
            Method::POST,
            &HeaderMap::new(),
            Some(Bytes::from_static(b"{}")),
            Duration::from_secs(5),
            ProxyLimits::default(),
        )
        .await
        .expect("sse ok");
        let bytes = gotcha::axum::body::to_bytes(res.into_body(), 1 << 16).await.expect("sse body");
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains(secret), "split-chunk SSE secret must be redacted: {text}");
        assert!(text.contains("[redacted]"), "redacted marker expected: {text}");
    }

    #[tokio::test]
    async fn proxy_enforces_header_timeout_and_sse_size_cap() {
        let (_dir, host) = make_host(vec![]);
        let client = make_http_client();

        // 1. Slow upstream exceeding header timeout -> 504 Gateway Timeout.
        let slow_stub = spawn_stub(Router::new().route(
            "/slow",
            any(|| async {
                tokio::time::sleep(Duration::from_millis(250)).await;
                (StatusCode::OK, [("content-type", "application/json")], "{}")
            }),
        ))
        .await;
        let slow_server = http_server("slow", format!("http://{slow_stub}/slow"), vec![]);
        let err = forward_request(
            up(&client, &slow_server, &host),
            Method::POST,
            &HeaderMap::new(),
            Some(Bytes::from_static(b"{}")),
            Duration::from_millis(50),
            ProxyLimits::default(),
        )
        .await
        .expect_err("slow upstream must time out");
        assert_eq!(err.status(), StatusCode::GATEWAY_TIMEOUT);

        // 2. Oversized SSE stream exceeding max_response_bytes aborts with stream error.
        let big_sse = spawn_stub(Router::new().route(
            "/big-sse",
            any(|| async {
                let s = stream::iter(vec![
                    Ok::<Bytes, std::io::Error>(Bytes::from(format!("data: {}\n\n", "x".repeat(200)))),
                ]);
                Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "text/event-stream")
                    .body(Body::from_stream(s))
                    .expect("sse")
            }),
        ))
        .await;
        let sse_server = http_server("big-sse", format!("http://{big_sse}/big-sse"), vec![]);
        let res = forward_request(
            up(&client, &sse_server, &host),
            Method::POST,
            &HeaderMap::new(),
            Some(Bytes::from_static(b"{}")),
            Duration::from_secs(5),
            ProxyLimits {
                max_response_bytes: 64,
                ..ProxyLimits::default()
            },
        )
        .await
        .expect("headers ok");
        assert!(
            gotcha::axum::body::to_bytes(res.into_body(), 1 << 16).await.is_err(),
            "oversized SSE body must terminate with an error"
        );
    }

    async fn body_text(res: Response) -> String {
        let bytes = gotcha::axum::body::to_bytes(res.into_body(), 1 << 20).await.expect("body");
        String::from_utf8_lossy(&bytes).into_owned()
    }

    fn tail(text: &str) -> String {
        let mut last: Vec<char> = text.chars().rev().take(40).collect();
        last.reverse();
        last.into_iter().collect()
    }

    /// M1: a non-JSON error body that echoes a stored credential across the
    /// 4 KiB bound shows no piece of it.
    #[tokio::test]
    async fn an_error_snippet_is_redacted_before_it_is_clipped() {
        const SECRET: &str = "example-upstream-aaaaaaaa";
        let (_dir, host) = make_host(vec![&format!("Bearer {SECRET}")]);
        let stub = spawn_stub(Router::new().route(
            "/mcp",
            any(|| async {
                let body = format!("{}{SECRET} trailing", "x".repeat(MAX_PROXY_ERROR_BYTES - 10));
                (StatusCode::INTERNAL_SERVER_ERROR, [("content-type", "text/plain")], body)
            }),
        ))
        .await;
        let server = http_server("example-memory", format!("http://{stub}/mcp"), vec![]);
        let client = make_http_client();
        let res = forward_request(
            up(&client, &server, &host),
            Method::POST,
            &HeaderMap::new(),
            Some(Bytes::from_static(b"{}")),
            Duration::from_secs(5),
            ProxyLimits::default(),
        )
        .await
        .expect("answered");
        assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let text = body_text(res).await;
        for n in 4..=SECRET.len() {
            assert!(!text.contains(&SECRET[..n]), "a {n}-byte prefix leaked: …{}", tail(&text));
        }
        assert!(text.chars().count() <= MAX_PROXY_ERROR_BYTES, "still clipped");
    }

    /// L1: an upstream refusing the stored credentials is told apart from the
    /// proxy refusing the client's token.
    #[tokio::test]
    async fn an_upstream_that_refuses_the_stored_credentials_is_a_502_not_a_401() {
        const SECRET: &str = "example-refused-aaaaaaaa";
        // r3 R3-1: echoed in a JSON body with `+` escaped as .NET writes it.
        const PLUS_SECRET: &str = "example+refused/bbbbbbbb=";
        let (_dir, host) = make_host(vec![&format!("Bearer {SECRET}"), &format!("Bearer {PLUS_SECRET}")]);
        let stub = spawn_stub(
            Router::new()
                .route(
                    "/401",
                    any(|| async { (StatusCode::UNAUTHORIZED, [("www-authenticate", "Bearer")], format!("bad token {SECRET}")) }),
                )
                .route("/403", any(|| async { (StatusCode::FORBIDDEN, format!("no access for {SECRET}")) }))
                .route(
                    "/json",
                    any(|| async {
                        (
                            StatusCode::UNAUTHORIZED,
                            [("content-type", "application/json")],
                            format!(r#"{{"error":"bad key {}","also":"{SECRET}"}}"#, PLUS_SECRET.replace('+', "\\u002B")),
                        )
                    }),
                ),
        )
        .await;
        let client = make_http_client();
        for (path, status) in [("401", 401u16), ("403", 403), ("json", 401)] {
            let server = http_server("example-memory", format!("http://{stub}/{path}"), vec![]);
            let res = forward_request(
                up(&client, &server, &host),
                Method::POST,
                &HeaderMap::new(),
                Some(Bytes::from_static(b"{}")),
                Duration::from_secs(5),
                ProxyLimits::default(),
            )
            .await
            .expect("answered");
            assert_eq!(res.status(), StatusCode::BAD_GATEWAY, "{status}");
            let upstream_status = res.headers().get(UPSTREAM_STATUS_HEADER).and_then(|v| v.to_str().ok()).map(str::to_string);
            assert_eq!(upstream_status.as_deref(), Some(status.to_string().as_str()));
            assert!(res.headers().get("www-authenticate").is_none());
            let body: serde_json::Value = serde_json::from_str(&body_text(res).await).expect("json");
            assert_eq!(body["error"], "upstream_auth_failed");
            let detail = body["detail"].as_str().expect("detail");
            assert!(detail.contains("[redacted]") && !detail.contains(SECRET), "{detail}");
            assert!(!detail.contains("bbbbbbbb"), "{path}: {detail}");
        }
    }

    /// L2: a stored credential echoed JSON-escaped (`\/`, `\u002f`) is redacted.
    #[tokio::test]
    async fn a_json_escaped_reflection_of_a_stored_credential_is_redacted() {
        let (_dir, host) = make_host(vec!["Bearer example/escaped/aaaaaaaa"]);
        // `c` and the SSE line escape `/` in upper case, as .NET does: no
        // listed form matches that, only the decoded string does (r2 N4).
        let stub = spawn_stub(
            Router::new()
                .route(
                    "/mcp",
                    any(|| async {
                        (
                            StatusCode::OK,
                            [("content-type", "application/json")],
                            r#"{"jsonrpc":"2.0","id":1,"result":{"a":"example\/escaped\/aaaaaaaa","b":"example\u002fescaped\u002faaaaaaaa","c":"example\u002Fescaped\u002Faaaaaaaa"}}"#,
                        )
                    }),
                )
                .route(
                    "/sse",
                    any(|| async {
                        (
                            StatusCode::OK,
                            [("content-type", "text/event-stream")],
                            "data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"c\":\"example\\u002Fescaped\\u002Faaaaaaaa\"}}\n\n",
                        )
                    }),
                ),
        )
        .await;
        let client = make_http_client();
        for path in ["mcp", "sse"] {
            let server = http_server("example-memory", format!("http://{stub}/{path}"), vec![]);
            let res = forward_request(
                up(&client, &server, &host),
                Method::POST,
                &HeaderMap::new(),
                Some(Bytes::from_static(b"{}")),
                Duration::from_secs(5),
                ProxyLimits::default(),
            )
            .await
            .expect("answered");
            let text = body_text(res).await;
            assert!(!text.contains("aaaaaaaa"), "{path}: {text}");
            let json = text.trim().strip_prefix("data: ").unwrap_or(&text);
            let parsed: serde_json::Value = serde_json::from_str(json).expect("still JSON");
            assert_eq!(parsed["result"]["c"], "[redacted]", "{path}");
        }
    }

    /// L3: an exchange redacts against the secrets read when it started, not
    /// a fresh read per SSE line.
    #[tokio::test]
    async fn an_sse_stream_redacts_against_the_snapshot_taken_when_it_started() {
        let (_dir, drive) = seeded_drive(vec!["example-snapshot-aaaaaaaa"]);
        let redactor = Arc::new(Redactor::snapshot(&drive.injections.host));
        // From here on a fresh read would no longer know the value.
        drive.mcp.store().remove("test-secrets").expect("remove");
        let stub = spawn_stub(Router::new().route(
            "/sse",
            any(|| async {
                (
                    StatusCode::OK,
                    [("content-type", "text/event-stream")],
                    "data: {\"echo\":\"example-snapshot-aaaaaaaa\"}\n\n",
                )
            }),
        ))
        .await;
        let server = http_server("example-memory", format!("http://{stub}/sse"), vec![]);
        let client = make_http_client();
        let res = forward_request(
            up(&client, &server, &redactor),
            Method::POST,
            &HeaderMap::new(),
            Some(Bytes::from_static(b"{}")),
            Duration::from_secs(5),
            ProxyLimits::default(),
        )
        .await
        .expect("answered");
        let text = body_text(res).await;
        assert!(!text.contains("example-snapshot-aaaaaaaa") && text.contains("[redacted]"), "{text}");
    }

    /// L7 and L11: an SSE stream holds its concurrency slot while it runs and
    /// gives it back as soon as the client goes away.
    #[tokio::test]
    async fn an_sse_stream_holds_its_slot_until_the_client_goes_away() {
        let (_dir, host) = make_host(vec![]);
        let stub = spawn_stub(Router::new().route(
            "/sse",
            any(|| async {
                let first = stream::iter([Ok::<Bytes, std::io::Error>(Bytes::from_static(b"data: {}\n\n"))]);
                Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "text/event-stream")
                    .body(Body::from_stream(first.chain(stream::pending())))
                    .expect("sse")
            }),
        ))
        .await;
        let server = http_server("example-memory", format!("http://{stub}/sse"), vec![]);
        let client = make_http_client();
        let slots = Arc::new(tokio::sync::Semaphore::new(1));
        let permit = Arc::clone(&slots).try_acquire_owned().expect("slot");
        let res = forward_request(
            Upstream {
                http: &client,
                server: &server,
                redactor: Arc::clone(&host),
                permit: Some(permit),
            },
            Method::POST,
            &HeaderMap::new(),
            Some(Bytes::from_static(b"{}")),
            Duration::from_secs(5),
            ProxyLimits::default(),
        )
        .await
        .expect("answered");
        let mut body = res.into_body().into_data_stream();
        let first = tokio::time::timeout(Duration::from_secs(5), body.next()).await.expect("first event");
        assert!(first.is_some());
        assert_eq!(slots.available_permits(), 0, "the open stream holds its slot");
        drop(body);
        let freed = tokio::time::timeout(Duration::from_secs(5), async {
            while slots.available_permits() == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(freed.is_ok(), "the slot comes back when the client goes away, not at the idle timeout");
    }

    /// r4 R4-2: text at the threshold or past it is redacted on a blocking
    /// thread, not on the runtime's; shorter text where it is.
    #[tokio::test]
    async fn long_text_is_redacted_off_the_runtime_thread() {
        fn thread_of(_: &Redactor, _: &str) -> String {
            format!("{:?}", std::thread::current().id())
        }
        let redactor = Arc::new(Redactor::of(["example-off-aaaaaaaa".to_string()]));
        let here = format!("{:?}", std::thread::current().id());
        assert_eq!(redact_off_thread(&redactor, "x".repeat(REDACT_OFF_THREAD_BYTES - 1), thread_of).await, here);
        assert_ne!(redact_off_thread(&redactor, "x".repeat(REDACT_OFF_THREAD_BYTES), thread_of).await, here);
    }

    /// r4 R4-2: a JSON body past the threshold, its value escaped, comes back
    /// redacted through that path.
    #[tokio::test]
    async fn a_large_json_body_is_redacted_too() {
        let (_dir, host) = make_host(vec!["Bearer example-large-aaaaaaaa"]);
        let stub = spawn_stub(Router::new().route(
            "/big",
            any(|| async {
                let body = format!(r#"{{"pad":"{}","key":"example\u002Dlarge-aaaaaaaa"}}"#, "x".repeat(REDACT_OFF_THREAD_BYTES));
                (StatusCode::OK, [("content-type", "application/json")], body)
            }),
        ))
        .await;
        let server = http_server("example-memory", format!("http://{stub}/big"), vec![]);
        let client = make_http_client();
        let res = forward_request(
            up(&client, &server, &host),
            Method::POST,
            &HeaderMap::new(),
            Some(Bytes::from_static(b"{}")),
            Duration::from_secs(5),
            ProxyLimits::default(),
        )
        .await
        .expect("answered");
        let text = body_text(res).await;
        assert!(text.len() > REDACT_OFF_THREAD_BYTES && !text.contains("aaaaaaaa"), "{}", &text[text.len() - 60..]);
        let parsed: serde_json::Value = serde_json::from_str(&text).expect("still JSON");
        assert_eq!(parsed["key"], "[redacted]");
    }

    /// N3: a client that stays connected but stops reading cannot hold its
    /// slot past the stream's max duration.
    #[tokio::test]
    async fn a_stalled_reader_gives_its_slot_back_at_the_max_duration() {
        let (_dir, host) = make_host(vec![]);
        let stub = spawn_stub(Router::new().route(
            "/flood",
            any(|| async {
                let event = Bytes::from(format!("data: {}\n\n", "x".repeat(16 * 1024)));
                let flood = stream::repeat_with(move || Ok::<Bytes, std::io::Error>(event.clone()));
                Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "text/event-stream")
                    .body(Body::from_stream(flood))
                    .expect("sse")
            }),
        ))
        .await;
        let server = http_server("example-memory", format!("http://{stub}/flood"), vec![]);
        let client = make_http_client();
        let slots = Arc::new(tokio::sync::Semaphore::new(1));
        let permit = Arc::clone(&slots).try_acquire_owned().expect("slot");
        let res = forward_request(
            Upstream {
                http: &client,
                server: &server,
                redactor: Arc::clone(&host),
                permit: Some(permit),
            },
            Method::POST,
            &HeaderMap::new(),
            Some(Bytes::from_static(b"{}")),
            Duration::from_secs(5),
            ProxyLimits {
                sse_max_duration: Duration::from_millis(300),
                ..ProxyLimits::default()
            },
        )
        .await
        .expect("answered");
        // Held, never read: the stream's buffer fills and its sends wait.
        let body = res.into_body();
        let freed = tokio::time::timeout(Duration::from_secs(3), async {
            while slots.available_permits() == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(freed.is_ok(), "the slot comes back at the max duration though the client is still connected");
        drop(body);
    }

    /// L11: an SSE stream ends when upstream goes quiet, and when it runs too long.
    #[tokio::test]
    async fn an_sse_stream_ends_on_its_idle_timeout_and_its_total_duration() {
        let (_dir, host) = make_host(vec![]);
        let stub = spawn_stub(
            Router::new()
                .route(
                    "/quiet",
                    any(|| async {
                        let first = stream::iter([Ok::<Bytes, std::io::Error>(Bytes::from_static(b"data: {}\n\n"))]);
                        Response::builder()
                            .status(StatusCode::OK)
                            .header("content-type", "text/event-stream")
                            .body(Body::from_stream(first.chain(stream::pending())))
                            .expect("sse")
                    }),
                )
                .route(
                    "/chatty",
                    any(|| async {
                        let ticks = stream::unfold((), |()| async {
                            tokio::time::sleep(Duration::from_millis(20)).await;
                            Some((Ok::<Bytes, std::io::Error>(Bytes::from_static(b"data: {}\n\n")), ()))
                        });
                        Response::builder()
                            .status(StatusCode::OK)
                            .header("content-type", "text/event-stream")
                            .body(Body::from_stream(ticks))
                            .expect("sse")
                    }),
                ),
        )
        .await;
        let client = make_http_client();
        for (path, limits) in [
            (
                "quiet",
                ProxyLimits {
                    sse_min_idle: Duration::from_millis(200),
                    ..ProxyLimits::default()
                },
            ),
            (
                "chatty",
                ProxyLimits {
                    sse_max_duration: Duration::from_millis(300),
                    ..ProxyLimits::default()
                },
            ),
        ] {
            let server = http_server("example-memory", format!("http://{stub}/{path}"), vec![]);
            let res = forward_request(
                up(&client, &server, &host),
                Method::POST,
                &HeaderMap::new(),
                Some(Bytes::from_static(b"{}")),
                Duration::from_millis(100),
                limits,
            )
            .await
            .expect("answered");
            let read = tokio::time::timeout(Duration::from_secs(10), gotcha::axum::body::to_bytes(res.into_body(), 1 << 20)).await;
            assert!(matches!(read, Ok(Err(_))), "{path}: the stream ends with an error well before the test's bound");
        }
    }

    /// L11: a session teardown waits at most five seconds.
    #[test]
    fn a_session_teardown_waits_at_most_five_seconds() {
        let mut server = http_server("example-memory", "http://127.0.0.1:9/mcp".into(), vec![]);
        server.timeout_secs = Some(300);
        assert_eq!(delete_timeout(&server), Duration::from_secs(5));
        server.timeout_secs = None;
        assert_eq!(delete_timeout(&server), Duration::from_secs(5));
        server.timeout_secs = Some(2);
        assert_eq!(delete_timeout(&server), Duration::from_secs(2));
    }

    /// Renewal: the same scope with a fresh lifetime, and no new token where a
    /// proxied request would be refused (a revoked session, another
    /// generation, an agent the filter leaves out).
    #[tokio::test]
    async fn a_token_is_renewed_with_its_scope_and_refused_where_a_request_would_be() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (_paths, drive) = crate::fake::drive(dir.path());
        let state = McpState { drive: Arc::clone(&drive) };
        let secret = droppen_notify::notify::store::secret(&drive.paths).await.expect("secret");
        let instance = drive.paths.instance().to_string();
        let create = McpServerUpdate {
            transport: Some(McpTransport::Http).into(),
            url: Some("http://127.0.0.1:9/mcp".to_string()).into(),
            agents: Some(vec!["example-agent".to_string()]).into(),
            ..Default::default()
        };
        let (server, _) = drive.mcp.store().upsert("example-memory", &create).expect("create");
        let now = u64::try_from(now_ms()).expect("now");
        let lease = crate::mcp::lease::Lease::new(&drive.paths, Source::Acp, "sess-1");
        let nonce = lease.nonce().to_string();
        let caller = |agent_id: &str, generation: &str| {
            let scope = TokenScope {
                source: Source::Acp,
                session_id: "sess-1",
                agent_id,
                server_id: "example-memory",
                generation,
                nonce: &nonce,
            };
            let token = mint_token_with_secret_at(&secret, &instance, scope, now - 50_000, Duration::from_secs(60)).expect("mint");
            verify_token_with_secret_at(&secret, &instance, &token, now).expect("verify")
        };
        let renew = |caller: McpProxyCaller| renew_token(State(state.clone()), caller, ApiPath("example-memory".to_string()));
        let code = |result: Result<Response, ApiError>| {
            let err = result.expect_err("refused");
            (err.status(), err.body()["error"].as_str().unwrap_or_default().to_string())
        };

        let old = caller("example-agent", &server.generation);
        let res = renew(old.clone()).await.expect("renewed");
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.headers().get(header::CACHE_CONTROL).and_then(|v| v.to_str().ok()), Some("no-store"));
        let body: serde_json::Value = serde_json::from_str(&body_text(res).await).expect("json");
        let renewed = verify_token_with_secret_at(&secret, &instance, body["token"].as_str().expect("token"), now + 30_000)
            .expect("the new token verifies after the old one expired");
        assert_eq!(
            (renewed.source(), renewed.session_id(), renewed.agent_id(), renewed.server_id(), renewed.generation(), renewed.nonce()),
            (old.source(), old.session_id(), old.agent_id(), old.server_id(), old.generation(), old.nonce()),
            "the same scope"
        );
        assert!(renewed.iat_ms() >= now, "a fresh lifetime");
        assert_eq!(renewed.exp_ms() - renewed.iat_ms(), u64::try_from(DEFAULT_TOKEN_TTL.as_millis()).expect("ttl"));
        assert_eq!(body["expiresAtMs"].as_u64(), Some(renewed.exp_ms()));

        assert_eq!(
            code(renew(caller("example-other-agent", &server.generation)).await),
            (StatusCode::FORBIDDEN, "mcp_proxy_agent_not_allowed".into())
        );
        assert_eq!(
            code(renew(caller("example-agent", "an-older-generation")).await),
            (StatusCode::UNAUTHORIZED, "mcp_proxy_token_revoked".into())
        );
        // r1 M3: once the process it was issued to ends, neither the token
        // nor its renewal is good any more.
        drop(lease);
        assert_eq!(code(renew(old.clone()).await), (StatusCode::UNAUTHORIZED, "mcp_proxy_token_revoked".into()));
        let ended = authorize_and_load(&state, &old, "example-memory").expect_err("refused");
        assert_eq!((ended.status(), ended.body()["error"].as_str()), (StatusCode::UNAUTHORIZED, Some("mcp_proxy_token_revoked")));
        let _lease = crate::mcp::lease::Lease::new(&drive.paths, Source::Acp, "sess-1");
        drive.mcp.revoke_session(Source::Acp, "sess-1");
        assert_eq!(code(renew(old).await), (StatusCode::UNAUTHORIZED, "mcp_proxy_token_revoked".into()));
    }

    /// DD-751 grace: a token an hour past its expiry renews, to a fresh token
    /// of its scope, while it proxies nothing; one past the grace renews
    /// nothing. Within the grace, another generation, an ended process or a
    /// revoked session refuse it as they would a live one.
    #[tokio::test]
    async fn a_token_expired_within_the_grace_renews_and_one_past_it_does_not() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (_paths, drive) = crate::fake::drive(dir.path());
        let state = McpState { drive: Arc::clone(&drive) };
        let secret = droppen_notify::notify::store::secret(&drive.paths).await.expect("secret");
        let instance = drive.paths.instance().to_string();
        let create = McpServerUpdate {
            transport: Some(McpTransport::Http).into(),
            url: Some("http://127.0.0.1:9/mcp".to_string()).into(),
            ..Default::default()
        };
        let (server, _) = drive.mcp.store().upsert("example-memory", &create).expect("create");
        let now = u64::try_from(now_ms()).expect("now");
        let lease = crate::mcp::lease::Lease::new(&drive.paths, Source::Acp, "sess-1");
        let other = crate::mcp::lease::Lease::new(&drive.paths, Source::Acp, "sess-2");
        let ttl_ms = u64::try_from(DEFAULT_TOKEN_TTL.as_millis()).expect("ttl");
        let grace_ms = u64::try_from(crate::mcp::lease::RENEWAL_GRACE.as_millis()).expect("grace");
        let hour = 3_600_000;
        // A token of `lease`'s process and `generation` that expired `ago`
        // milliseconds ago, and its caller as the guard proved it when it was
        // issued.
        let expired_of = |lease: &crate::mcp::lease::Lease, session_id: &str, ago: u64, generation: &str| {
            let scope = TokenScope {
                source: Source::Acp,
                session_id,
                agent_id: "example-agent",
                server_id: "example-memory",
                generation,
                nonce: lease.nonce(),
            };
            let issued = now - ttl_ms - ago;
            let token = mint_token_with_secret_at(&secret, &instance, scope, issued, DEFAULT_TOKEN_TTL).expect("mint");
            let caller = verify_token_with_secret_at(&secret, &instance, &token, issued + 1).expect("verify");
            (token, caller)
        };
        let expired = |ago: u64, generation: &str| expired_of(&lease, "sess-1", ago, generation);
        let renew = |caller: McpProxyCaller| renew_token(State(state.clone()), caller, ApiPath("example-memory".to_string()));
        let code = |result: Result<Response, ApiError>| {
            let err = result.expect_err("refused");
            (err.status(), err.body()["error"].as_str().unwrap_or_default().to_string())
        };
        let expired_code = (StatusCode::UNAUTHORIZED, "mcp_proxy_token_expired".to_string());
        let revoked = (StatusCode::UNAUTHORIZED, "mcp_proxy_token_revoked".to_string());

        let (token, caller) = expired(hour, &server.generation);
        let gone = Some(droppen_http::identity::McpProxyRefusal::Expired);
        assert_eq!(verify_token_with_secret_at(&secret, &instance, &token, now).err(), gone, "it proxies nothing");
        assert!(crate::mcp::verify_proxy_renewal_with_secret_at(&secret, &instance, &token, now).is_ok(), "the guard lets it renew");
        let res = renew(caller.clone()).await.expect("renewed an hour past its expiry");
        let body: serde_json::Value = serde_json::from_str(&body_text(res).await).expect("json");
        let renewed = verify_token_with_secret_at(&secret, &instance, body["token"].as_str().expect("token"), now + 1).expect("a live token");
        assert_eq!((renewed.session_id(), renewed.server_id(), renewed.nonce()), (caller.session_id(), caller.server_id(), caller.nonce()));

        let (token, caller) = expired(grace_ms + hour, &server.generation);
        assert_eq!(crate::mcp::verify_proxy_renewal_with_secret_at(&secret, &instance, &token, now).err(), gone, "the guard");
        assert_eq!(code(renew(caller).await), expired_code, "the route");

        assert_eq!(code(renew(expired(hour, "an-older-generation").1).await), revoked, "another generation");
        let (_, of_other) = expired_of(&other, "sess-2", hour, &server.generation);
        drive.mcp.revoke_session(Source::Acp, "sess-2");
        assert_eq!(code(renew(of_other).await), revoked, "the session revoked, its process running");
        let (_, caller) = expired(hour, &server.generation);
        drop(lease);
        assert_eq!(code(renew(caller).await), revoked, "the process ended");
    }

    /// r1 M1: a revocation that lands between a renewal's checks and its new
    /// token is not outrun: the renewal is refused. So is one whose process
    /// ends in between.
    #[tokio::test]
    async fn a_revocation_landing_mid_renewal_refuses_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (_paths, drive) = crate::fake::drive(dir.path());
        let state = McpState { drive: Arc::clone(&drive) };
        let secret = droppen_notify::notify::store::secret(&drive.paths).await.expect("secret");
        let instance = drive.paths.instance().to_string();
        let create = McpServerUpdate {
            transport: Some(McpTransport::Http).into(),
            url: Some("http://127.0.0.1:9/mcp".to_string()).into(),
            ..Default::default()
        };
        let (server, _) = drive.mcp.store().upsert("example-memory", &create).expect("create");
        let now = u64::try_from(now_ms()).expect("now");
        let caller_of = |lease: &crate::mcp::lease::Lease| {
            let scope = TokenScope {
                source: Source::Acp,
                session_id: "sess-1",
                agent_id: "example-agent",
                server_id: "example-memory",
                generation: &server.generation,
                nonce: lease.nonce(),
            };
            let token = mint_token_with_secret_at(&secret, &instance, scope, now - 5_000, Duration::from_secs(60)).expect("mint");
            verify_token_with_secret_at(&secret, &instance, &token, now).expect("verify")
        };
        let lease = crate::mcp::lease::Lease::new(&drive.paths, Source::Acp, "sess-1");
        let caller = caller_of(&lease);
        let revoked = renew(&state, &caller, "example-memory", async {
            drive.mcp.revoke_session(Source::Acp, "sess-1");
            // The new token is issued a few milliseconds after the mark.
            tokio::time::sleep(Duration::from_millis(5)).await;
        })
        .await
        .expect_err("refused");
        assert_eq!((revoked.status(), revoked.body()["error"].as_str()), (StatusCode::UNAUTHORIZED, Some("mcp_proxy_token_revoked")));

        let dir = tempfile::tempdir().expect("tempdir");
        let (_paths, drive) = crate::fake::drive(dir.path());
        let state = McpState { drive: Arc::clone(&drive) };
        let secret = droppen_notify::notify::store::secret(&drive.paths).await.expect("secret");
        let (server, _) = drive.mcp.store().upsert("example-memory", &create).expect("create");
        let lease = crate::mcp::lease::Lease::new(&drive.paths, Source::Acp, "sess-1");
        let scope = TokenScope {
            source: Source::Acp,
            session_id: "sess-1",
            agent_id: "example-agent",
            server_id: "example-memory",
            generation: &server.generation,
            nonce: lease.nonce(),
        };
        let token = mint_token_with_secret_at(&secret, &instance, scope, now - 5_000, Duration::from_secs(60)).expect("mint");
        let caller = verify_token_with_secret_at(&secret, &instance, &token, now).expect("verify");
        let ended = renew(&state, &caller, "example-memory", async move { drop(lease) }).await.expect_err("refused");
        assert_eq!(ended.status(), StatusCode::UNAUTHORIZED);
    }

    /// The proxy's own refusals: each a stable code, and the generation, the
    /// agent filter, the session revocation and the concurrency cap enforced.
    #[tokio::test]
    async fn the_proxy_refuses_with_stable_codes() {
        const SECRET: &[u8] = b"test-secret-aaaaaaaaaaaaaaaaaaaa";
        let dir = tempfile::tempdir().expect("tempdir");
        let (_paths, drive) = crate::fake::drive(dir.path());
        let state = McpState { drive: Arc::clone(&drive) };
        let create = McpServerUpdate {
            transport: Some(McpTransport::Http).into(),
            url: Some("http://127.0.0.1:9/mcp".to_string()).into(),
            agents: Some(vec!["example-agent".to_string()]).into(),
            ..Default::default()
        };
        let (server, _) = drive.mcp.store().upsert("example-memory", &create).expect("create");
        let now = u64::try_from(now_ms()).expect("now");
        let leases = [
            crate::mcp::lease::Lease::new(&drive.paths, Source::Acp, "sess-1"),
            crate::mcp::lease::Lease::new(&drive.paths, Source::Acp, "sess-2"),
        ];
        let caller = |session_id: &str, agent_id: &str, server_id: &str, generation: &str, iat_ms: u64| {
            let lease = if session_id == "sess-1" { &leases[0] } else { &leases[1] };
            let scope = TokenScope {
                source: Source::Acp,
                session_id,
                agent_id,
                server_id,
                generation,
                nonce: lease.nonce(),
            };
            let token = mint_token_with_secret_at(SECRET, "default", scope, iat_ms, Duration::from_secs(60)).expect("mint");
            verify_token_with_secret_at(SECRET, "default", &token, iat_ms + 1).expect("verify")
        };
        let code = |result: Result<McpServer, ApiError>| {
            let err = result.expect_err("refused");
            (err.status(), err.body()["error"].as_str().unwrap_or_default().to_string())
        };
        let id = "example-memory";

        let ok = caller("sess-1", "example-agent", id, &server.generation, now);
        assert_eq!(authorize_and_load(&state, &ok, id).expect("admitted").id, id);
        assert_eq!(
            code(authorize_and_load(&state, &ok, "example-other")),
            (StatusCode::FORBIDDEN, "mcp_proxy_server_mismatch".into())
        );
        let other_agent = caller("sess-1", "example-other-agent", id, &server.generation, now);
        assert_eq!(
            code(authorize_and_load(&state, &other_agent, id)),
            (StatusCode::FORBIDDEN, "mcp_proxy_agent_not_allowed".into())
        );
        let old_generation = caller("sess-1", "example-agent", id, "an-older-generation", now);
        assert_eq!(
            code(authorize_and_load(&state, &old_generation, id)),
            (StatusCode::UNAUTHORIZED, "mcp_proxy_token_revoked".into())
        );

        // Every slot taken: the next request is a 429.
        let held: Vec<_> = (0..crate::mcp::MAX_PROXY_CONCURRENCY)
            .map(|_| drive.mcp.proxy_permit(id).expect("slot"))
            .collect();
        let busy = admit(&state, &ok, id).expect_err("busy");
        assert_eq!((busy.status(), busy.body()["error"].as_str()), (StatusCode::TOO_MANY_REQUESTS, Some("mcp_proxy_busy")));
        drop(held);
        assert!(admit(&state, &ok, id).is_ok());

        drive.mcp.revoke_session(Source::Acp, "sess-1");
        assert_eq!(
            code(authorize_and_load(&state, &ok, id)),
            (StatusCode::UNAUTHORIZED, "mcp_proxy_token_revoked".into())
        );

        let fresh = caller("sess-2", "example-agent", id, &server.generation, now);
        drive
            .mcp
            .store()
            .upsert(id, &McpServerUpdate { enabled: Some(false).into(), ..Default::default() })
            .expect("disable");
        assert_eq!(code(authorize_and_load(&state, &fresh, id)), (StatusCode::FORBIDDEN, "mcp_server_disabled".into()));
        drive.mcp.store().remove(id).expect("remove");
        assert_eq!(code(authorize_and_load(&state, &fresh, id)), (StatusCode::NOT_FOUND, "mcp_server_not_found".into()));
    }

    /// A request to a server on this computer goes to it straight, though the
    /// environment names a proxy: the proxy could not reach it, and would be
    /// handed its stored credentials. One to a server away from it takes the
    /// user's.
    #[tokio::test]
    async fn a_request_to_a_server_on_this_computer_takes_no_proxy() {
        use crate::mcp::behind_a_proxy;
        if let Some(seen) = behind_a_proxy::rerun("mcp::proxy::tests::a_request_to_a_server_on_this_computer_takes_no_proxy") {
            assert!(
                seen.iter().all(|request| !request.contains("127.0.0.1") && !request.contains("localhost") && !request.contains("cccccccc")),
                "nothing for this computer reached the proxy: {seen:?}"
            );
            assert!(seen.iter().any(|request| request.contains("example.test")), "a server away from it went through it: {seen:?}");
            return;
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let (_paths, drive) = crate::fake::drive(dir.path());
        let state = McpState { drive: Arc::clone(&drive) };
        let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let record = seen.clone();
        let stub = Router::new().route(
            "/mcp",
            any(move |headers: HeaderMap| {
                let record = record.clone();
                async move {
                    let auth = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("");
                    record.lock().unwrap().push(auth.to_string());
                    (StatusCode::OK, [("content-type", "application/json")], r#"{"jsonrpc":"2.0","id":1,"result":{}}"#)
                }
            }),
        );
        let addr = spawn_stub(stub).await;
        let ping = || Some(Bytes::from_static(br#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#));
        for here in [format!("http://{addr}/mcp"), format!("http://localhost:{}/mcp", addr.port())] {
            let server = http_server("example-memory", here.clone(), vec![("Authorization", "Bearer example-proxy-cccccccc")]);
            let permit = drive.mcp.proxy_permit(&server.id).expect("a free slot");
            let res = forward_request(upstream(&state, &server, permit), Method::POST, &HeaderMap::new(), ping(), Duration::from_secs(5), ProxyLimits::default())
                .await
                .expect("proxied");
            assert_eq!(res.status(), StatusCode::OK, "{here}");
        }
        assert_eq!(
            *seen.lock().unwrap(),
            vec!["Bearer example-proxy-cccccccc".to_string(); 2],
            "the server on this computer got its credentials itself"
        );
        let away = http_server("example-memory", "http://example.test/mcp".into(), vec![("Authorization", "Bearer example-away-dddddddd")]);
        let permit = drive.mcp.proxy_permit(&away.id).expect("a free slot");
        let _ = forward_request(upstream(&state, &away, permit), Method::POST, &HeaderMap::new(), ping(), Duration::from_secs(5), ProxyLimits::default()).await;
        behind_a_proxy::done();
    }

    /// A `stdio` server through the proxy: `initialize` starts and names its
    /// process, a request is answered as an event stream with the stored
    /// variable it echoes redacted, a notification is accepted, and the
    /// upstream session is the caller's alone. `DELETE` ends it, and so does
    /// revoking the session.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_stdio_server_is_served_from_a_process_of_its_own() {
        const SECRET: &[u8] = b"test-secret-aaaaaaaaaaaaaaaaaaaa";
        const TOKEN: &str = "example-hosted-aaaaaaaa";
        let dir = tempfile::tempdir().expect("tempdir");
        let (_paths, drive) = crate::fake::drive(dir.path());
        let state = McpState { drive: Arc::clone(&drive) };
        let script = crate::mcp::host::test_server::write(dir.path());
        let create = McpServerUpdate {
            transport: Some(McpTransport::Stdio).into(),
            command: Some(script.to_string_lossy().into_owned()).into(),
            env: Some(format!("EXAMPLE_TOKEN={TOKEN}")).into(),
            ..Default::default()
        };
        let (server, _) = drive.mcp.store().upsert("example-local", &create).expect("create");
        let now = u64::try_from(now_ms()).expect("now");
        let leases = [
            crate::mcp::lease::Lease::new(&drive.paths, Source::Acp, "sess-1"),
            crate::mcp::lease::Lease::new(&drive.paths, Source::Acp, "sess-2"),
        ];
        let caller = |session_id: &str| {
            let lease = if session_id == "sess-1" { &leases[0] } else { &leases[1] };
            let scope = TokenScope {
                source: Source::Acp,
                session_id,
                agent_id: "example-agent",
                server_id: "example-local",
                generation: &server.generation,
                nonce: lease.nonce(),
            };
            let token = mint_token_with_secret_at(SECRET, "default", scope, now, Duration::from_secs(60)).expect("mint");
            verify_token_with_secret_at(SECRET, "default", &token, now + 1).expect("verify")
        };
        let post = |caller: McpProxyCaller, sid: Option<String>, body: serde_json::Value| {
            let state = state.clone();
            async move {
                let mut headers = HeaderMap::new();
                if let Some(sid) = sid {
                    headers.insert(HEADER_MCP_SESSION_ID, HeaderValue::from_str(&sid).expect("sid"));
                }
                proxy_post(State(state), caller, ApiPath("example-local".to_string()), headers, Bytes::from(body.to_string())).await
            }
        };
        let error = |result: Result<Response, ApiError>| {
            let err = result.expect_err("refused");
            (err.status(), err.body()["error"].as_str().unwrap_or_default().to_string())
        };
        let initialize = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26"}});
        let echo = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "echo", "arguments": {}}});

        let started = post(caller("sess-1"), None, initialize.clone()).await.expect("started");
        assert_eq!(started.status(), StatusCode::OK);
        let sid = started.headers().get(HEADER_MCP_SESSION_ID).and_then(|v| v.to_str().ok()).expect("a session id").to_string();
        assert!(body_text(started).await.contains("example-local"));

        let accepted = post(caller("sess-1"), Some(sid.clone()), json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await.expect("accepted");
        assert_eq!(accepted.status(), StatusCode::ACCEPTED);

        let answered = post(caller("sess-1"), Some(sid.clone()), echo.clone()).await.expect("answered");
        assert_eq!(answered.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()), Some("text/event-stream"));
        let events = body_text(answered).await;
        assert!(events.contains("token [redacted]") && !events.contains(TOKEN), "{events}");

        // Someone else's session id is no session of theirs.
        assert_eq!(error(post(caller("sess-2"), Some(sid.clone()), echo.clone()).await), (StatusCode::NOT_FOUND, "mcp_session_not_found".into()));
        assert_eq!(error(post(caller("sess-1"), None, echo.clone()).await), (StatusCode::BAD_REQUEST, "mcp_session_required".into()));
        assert_eq!(error(post(caller("sess-1"), Some(sid.clone()), json!([echo.clone()])).await), (StatusCode::BAD_REQUEST, "mcp_batch_unsupported".into()));
        let streamed = proxy_get(State(state.clone()), caller("sess-1"), ApiPath("example-local".to_string()), HeaderMap::new()).await;
        assert_eq!(streamed.expect_err("no stream").status(), StatusCode::METHOD_NOT_ALLOWED);

        // DELETE ends it.
        let mut named = HeaderMap::new();
        named.insert(HEADER_MCP_SESSION_ID, HeaderValue::from_str(&sid).expect("sid"));
        let closed = proxy_delete(State(state.clone()), caller("sess-1"), ApiPath("example-local".to_string()), named).await.expect("closed");
        assert_eq!(closed.status(), StatusCode::NO_CONTENT);
        assert_eq!(error(post(caller("sess-1"), Some(sid.clone()), echo.clone()).await), (StatusCode::NOT_FOUND, "mcp_session_not_found".into()));
        assert_eq!(drive.mcp.stdio().len(), 0);

        // Revoking the session ends its processes.
        let again = post(caller("sess-1"), None, initialize).await.expect("started again");
        let sid = again.headers().get(HEADER_MCP_SESSION_ID).and_then(|v| v.to_str().ok()).expect("a session id").to_string();
        assert_eq!(drive.mcp.stdio().len(), 1);
        drive.mcp.revoke_session(Source::Acp, "sess-1");
        assert_eq!(drive.mcp.stdio().len(), 0);
        assert!(drive.mcp.stdio().get(&sid).is_none());
    }
}
