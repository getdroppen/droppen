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
//!   * SSE total stream duration cap: [`PROXY_SSE_MAX_DURATION`] (600 s).
//! * **Size limits**:
//!   * Request body cap (`POST`): [`MAX_PROXY_REQUEST_BYTES`] (16 MiB).
//!   * Response body cap (JSON or cumulative SSE bytes): [`MAX_PROXY_RESPONSE_BYTES`] (16 MiB).
//!   * Non-JSON error snippet cap: [`MAX_PROXY_ERROR_BYTES`] (4 KiB).
//! * **Redaction**: All UTF-8 JSON bodies, line-by-line SSE chunks, and error
//!   snippets pass through [`droppen_provider::RunHost::redact`] before leaving
//!   the proxy, scrubbing configured upstream secrets even if an upstream server
//!   reflects them in a response.

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::stream;
use gotcha::axum::body::{Body, Bytes};
use gotcha::axum::http::header::{self, HeaderName, HeaderValue};
use gotcha::axum::http::{HeaderMap, Method, StatusCode};
use gotcha::axum::response::Response;
use gotcha::State;
use tokio::sync::mpsc;

use droppen_base::text::clip;
use droppen_http::error::{ApiError, Hinted};
use droppen_http::extract::ApiPath;
use droppen_provider::RunHost;

use super::routes::McpState;
use super::store::{validate_server_id, McpServer, McpTransport};
use super::token::McpProxyCaller;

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

/// `POST /api/mcp-proxy/{id}` — forward a Streamable HTTP JSON-RPC request,
/// notification, or batch to the configured upstream MCP server.
pub(crate) async fn proxy_post(
    State(state): State<McpState>,
    caller: McpProxyCaller,
    ApiPath(id): ApiPath<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let server = authorize_and_load(&state, &caller, &id)?;
    let timeout = Duration::from_secs(u64::from(server.effective_timeout_secs()));
    forward_request(
        state.drive.mcp.proxy_http(),
        &state.drive.injections.host,
        &server,
        Method::POST,
        &headers,
        Some(body),
        timeout,
        ProxyLimits::default(),
    )
    .await
}

/// `DELETE /api/mcp-proxy/{id}` — forward a Streamable HTTP session teardown
/// (`Mcp-Session-Id`) to the configured upstream MCP server.
pub(crate) async fn proxy_delete(
    State(state): State<McpState>,
    caller: McpProxyCaller,
    ApiPath(id): ApiPath<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let server = authorize_and_load(&state, &caller, &id)?;
    let timeout = Duration::from_secs(u64::from(server.effective_timeout_secs().min(PROXY_DELETE_TIMEOUT_SECS)));
    forward_request(
        state.drive.mcp.proxy_http(),
        &state.drive.injections.host,
        &server,
        Method::DELETE,
        &headers,
        None,
        timeout,
        ProxyLimits::default(),
    )
    .await
}

/// `GET /api/mcp-proxy/{id}` — forward a Streamable HTTP server-initiated SSE
/// stream request to the configured upstream MCP server.
pub(crate) async fn proxy_get(
    State(state): State<McpState>,
    caller: McpProxyCaller,
    ApiPath(id): ApiPath<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let server = authorize_and_load(&state, &caller, &id)?;
    let timeout = Duration::from_secs(u64::from(server.effective_timeout_secs()));
    forward_request(
        state.drive.mcp.proxy_http(),
        &state.drive.injections.host,
        &server,
        Method::GET,
        &headers,
        None,
        timeout,
        ProxyLimits::default(),
    )
    .await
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
    if state.drive.mcp.is_revoked(caller) {
        return Err(ApiError::refusal(
            StatusCode::UNAUTHORIZED,
            Hinted {
                error: "token_revoked",
                hint: "MCP proxy token has been revoked",
            },
        ));
    }
    let Some(server) = state.drive.mcp.store().get(id) else {
        return Err(ApiError::refusal(
            StatusCode::NOT_FOUND,
            Hinted {
                error: "mcp_server_not_found",
                hint: "MCP server is not configured on this instance",
            },
        ));
    };
    if !server.enabled {
        return Err(ApiError::refusal(
            StatusCode::FORBIDDEN,
            Hinted {
                error: "mcp_server_disabled",
                hint: "MCP server is currently disabled",
            },
        ));
    }
    if server.transport != McpTransport::Http {
        return Err(ApiError::refusal(
            StatusCode::BAD_REQUEST,
            Hinted {
                error: "mcp_server_not_http",
                hint: "loopback MCP proxy only serves HTTP transport MCP servers",
            },
        ));
    }
    Ok(server)
}

/// Forward one HTTP request to `server`, injecting stored headers and redacting
/// all returned UTF-8 content and error diagnostics.
#[allow(clippy::too_many_arguments)]
async fn forward_request(
    http: &reqwest::Client,
    host: &Arc<RunHost>,
    server: &McpServer,
    method: Method,
    client_headers: &HeaderMap,
    body: Option<Bytes>,
    header_timeout: Duration,
    limits: ProxyLimits,
) -> Result<Response, ApiError> {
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
            let safe = host.redact(&error.without_url().to_string());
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
            Arc::clone(host),
            server.id.clone(),
            idle_timeout,
            limits.sse_max_duration,
            limits.max_response_bytes,
        );
        return build_response(status, forwarded_headers, stream_body);
    }

    if status.is_success() || is_json(&content_type) {
        let raw = read_bounded_body(upstream, header_timeout, limits.max_response_bytes, &server.id).await?;
        let text = String::from_utf8_lossy(&raw);
        let redacted = host.redact(&text);
        return build_response(status, forwarded_headers, Body::from(redacted));
    }

    // Non-JSON 4xx / 5xx diagnostic: read bounded snippet and redact.
    let snippet = read_error_snippet(upstream, header_timeout.min(Duration::from_secs(5)), MAX_PROXY_ERROR_BYTES).await;
    let redacted = clip(&host.redact(&snippet), MAX_PROXY_ERROR_BYTES);
    let mut err_headers = forwarded_headers;
    err_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    build_response(status, err_headers, Body::from(redacted))
}

/// Apply allowlisted MCP client headers, then inject configured upstream
/// headers from `instance_db` (stored headers always take precedence).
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

fn is_event_stream(content_type: &str) -> bool {
    content_type
        .split(';')
        .next()
        .is_some_and(|media| media.trim().eq_ignore_ascii_case("text/event-stream"))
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

/// Best-effort bounded read of an upstream error body snippet.
async fn read_error_snippet(mut response: reqwest::Response, timeout: Duration, max_bytes: usize) -> String {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut buf = Vec::new();
    while buf.len() < max_bytes {
        let Some(remaining) = deadline.checked_duration_since(tokio::time::Instant::now()) else {
            break;
        };
        match tokio::time::timeout(remaining, response.chunk()).await {
            Ok(Ok(Some(chunk))) => {
                let take = chunk.len().min(max_bytes - buf.len());
                buf.extend_from_slice(&chunk[..take]);
            }
            _ => break,
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

/// Stream an upstream `text/event-stream` response line-by-line with zero
/// full-response buffering, redacting every line through `host.redact` so
/// secrets split across TCP chunk boundaries cannot leak.
fn stream_redacted_sse(
    mut response: reqwest::Response,
    host: Arc<RunHost>,
    server_id: String,
    idle_timeout: Duration,
    max_duration: Duration,
    max_bytes: usize,
) -> Body {
    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(16);
    tokio::spawn(async move {
        let stream_deadline = tokio::time::Instant::now() + max_duration;
        let mut total_bytes: usize = 0;
        let mut line_buf: Vec<u8> = Vec::new();

        loop {
            let Some(until_max) = stream_deadline.checked_duration_since(tokio::time::Instant::now()) else {
                tracing::warn!(server_id = %server_id, "mcp proxy SSE stream reached max duration");
                let _ = tx.send(Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "SSE max duration"))).await;
                return;
            };
            let wait = idle_timeout.min(until_max);
            let chunk = match tokio::time::timeout(wait, response.chunk()).await {
                Ok(Ok(Some(chunk))) => chunk,
                Ok(Ok(None)) => {
                    if !line_buf.is_empty() {
                        let text = String::from_utf8_lossy(&line_buf);
                        let redacted = host.redact(&text);
                        let _ = tx.send(Ok(Bytes::from(redacted))).await;
                    }
                    return;
                }
                Ok(Err(_)) => {
                    let _ = tx
                        .send(Err(std::io::Error::new(
                            std::io::ErrorKind::UnexpectedEof,
                            "upstream SSE stream error",
                        )))
                        .await;
                    return;
                }
                Err(_) => {
                    tracing::warn!(server_id = %server_id, "mcp proxy SSE stream idle timeout");
                    let _ = tx
                        .send(Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "SSE idle timeout")))
                        .await;
                    return;
                }
            };

            total_bytes = total_bytes.saturating_add(chunk.len());
            if total_bytes > max_bytes {
                tracing::warn!(server_id = %server_id, max_bytes, "mcp proxy SSE stream exceeded size limit");
                let _ = tx
                    .send(Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "SSE response exceeded size limit",
                    )))
                    .await;
                return;
            }

            line_buf.extend_from_slice(&chunk);
            // Flush every complete `\n`-delimited line immediately so events
            // stream incrementally without buffering the whole response.
            if let Some(last_nl) = line_buf.iter().rposition(|&b| b == b'\n') {
                let complete = line_buf.drain(..=last_nl).collect::<Vec<u8>>();
                let text = String::from_utf8_lossy(&complete);
                let redacted = host.redact(&text);
                if tx.send(Ok(Bytes::from(redacted))).await.is_err() {
                    return;
                }
            }
        }
    });

    let stream = stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|item| (item, rx)) });
    Body::from_stream(stream)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use gotcha::axum::routing::any;
    use gotcha::axum::Router;

    use crate::mcp::store::{HttpHeader, McpHeaderInput, McpServer, McpServerUpdate, McpTransport};

    fn make_host(secrets: Vec<&str>) -> (tempfile::TempDir, Arc<RunHost>) {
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
        (dir, drive.injections.host.clone())
    }

    fn make_http_client() -> reqwest::Client {
        reqwest::Client::builder()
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
            &client,
            &host,
            &server,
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
            &client,
            &host,
            &server,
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
            &client,
            &host,
            &big_server,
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
            &client,
            &host,
            &sse_server,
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
            &client,
            &host,
            &slow_server,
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
            &client,
            &host,
            &sse_server,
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
}
