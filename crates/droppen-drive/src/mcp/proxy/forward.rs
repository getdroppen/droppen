//! Upstream HTTP forwarding, header filtering, bounded response reading, and
//! redacted SSE streaming for the loopback MCP proxy.

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::stream;
use gotcha::axum::body::{Body, Bytes};
use gotcha::axum::http::header::{self, HeaderName, HeaderValue};
use gotcha::axum::http::{HeaderMap, Method, StatusCode};
use gotcha::axum::response::Response;
use tokio::sync::{mpsc, OwnedSemaphorePermit};

use droppen_base::text::clip;
use droppen_http::error::ApiError;

use crate::mcp_io::is_event_stream;

use super::super::redact::{redact_bounded, Redactor};
use super::super::routes::McpState;
use super::super::store::{McpServer, MAX_HEADER_VALUE};
use super::{ProxyLimits, HEADER_MCP_SESSION_ID, MAX_PROXY_ERROR_BYTES, PROXY_DELETE_TIMEOUT_SECS, UPSTREAM_STATUS_HEADER};

/// How far an error snippet is read past [`MAX_PROXY_ERROR_BYTES`], so a
/// stored value that starts inside the shown part is redacted whole.
const ERROR_SNIPPET_READ_BYTES: usize = MAX_PROXY_ERROR_BYTES + MAX_HEADER_VALUE;

/// Header name advertising the negotiated MCP protocol version.
const HEADER_MCP_PROTOCOL_VERSION: &str = "mcp-protocol-version";
/// Header name for SSE resumption on `GET`.
const HEADER_LAST_EVENT_ID: &str = "last-event-id";

/// What one proxied request goes upstream with: the server, the snapshot of
/// secrets its responses are redacted against, and its concurrency slot.
pub(super) struct Upstream<'a> {
    pub(super) http: &'a reqwest::Client,
    pub(super) server: &'a McpServer,
    pub(super) redactor: Arc<Redactor>,
    /// Held until the response is done, the SSE stream included.
    pub(super) permit: Option<OwnedSemaphorePermit>,
}

/// How long a session teardown waits: the server's timeout, at most
/// [`PROXY_DELETE_TIMEOUT_SECS`].
pub(super) fn delete_timeout(server: &McpServer) -> Duration {
    Duration::from_secs(u64::from(server.effective_timeout_secs().min(PROXY_DELETE_TIMEOUT_SECS)))
}

pub(super) fn upstream<'a>(state: &'a McpState, server: &'a McpServer, permit: OwnedSemaphorePermit) -> Upstream<'a> {
    Upstream {
        http: state.drive.mcp.proxy_http_for(&server.url),
        server,
        redactor: Arc::new(Redactor::snapshot(&state.drive.injections.host)),
        permit: Some(permit),
    }
}

/// Forward one HTTP request upstream, injecting stored headers and redacting
/// all returned UTF-8 content and error diagnostics.
pub(super) async fn forward_request(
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
pub(super) fn safe_client_header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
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

pub(super) fn build_response(status: StatusCode, headers: HeaderMap, body: Body) -> Result<Response, ApiError> {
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
pub(super) const REDACT_OFF_THREAD_BYTES: usize = 256 * 1024;

/// `redact` applied to `text`, on a blocking thread when `text` is long.
pub(super) async fn redact_off_thread(redactor: &Arc<Redactor>, text: String, redact: fn(&Redactor, &str) -> String) -> String {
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
pub(super) async fn send_by(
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
