use super::*;
use serde_json::json;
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
    droppen_base::outbound::ensure_tls_provider();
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
            let auth = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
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
    let server = http_server(
        "example-memory",
        format!("http://{addr}/mcp"),
        vec![("Authorization", &format!("Bearer {secret}"))],
    );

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
    assert!(
        res.headers().get("set-cookie").is_none(),
        "non-allowlisted response headers must be stripped"
    );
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
            let s = stream::iter(vec![Ok::<Bytes, std::io::Error>(Bytes::from(format!("data: {}\n\n", "x".repeat(200))))]);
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
        let upstream_status = res
            .headers()
            .get(UPSTREAM_STATUS_HEADER)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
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
    assert_eq!(
        redact_off_thread(&redactor, "x".repeat(REDACT_OFF_THREAD_BYTES - 1), thread_of).await,
        here
    );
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
            let body = format!(
                r#"{{"pad":"{}","key":"example\u002Dlarge-aaaaaaaa"}}"#,
                "x".repeat(REDACT_OFF_THREAD_BYTES)
            );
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
    assert!(
        text.len() > REDACT_OFF_THREAD_BYTES && !text.contains("aaaaaaaa"),
        "{}",
        &text[text.len() - 60..]
    );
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
    assert!(
        freed.is_ok(),
        "the slot comes back at the max duration though the client is still connected"
    );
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
        assert!(
            matches!(read, Ok(Err(_))),
            "{path}: the stream ends with an error well before the test's bound"
        );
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
        (
            renewed.source(),
            renewed.session_id(),
            renewed.agent_id(),
            renewed.server_id(),
            renewed.generation(),
            renewed.nonce()
        ),
        (
            old.source(),
            old.session_id(),
            old.agent_id(),
            old.server_id(),
            old.generation(),
            old.nonce()
        ),
        "the same scope"
    );
    assert!(renewed.iat_ms() >= now, "a fresh lifetime");
    assert_eq!(
        renewed.exp_ms() - renewed.iat_ms(),
        u64::try_from(DEFAULT_TOKEN_TTL.as_millis()).expect("ttl")
    );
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
    assert_eq!(
        code(renew(old.clone()).await),
        (StatusCode::UNAUTHORIZED, "mcp_proxy_token_revoked".into())
    );
    let ended = ProxyCall { state: &state, caller: &old }
        .authorize_and_load("example-memory")
        .expect_err("refused");
    assert_eq!(
        (ended.status(), ended.body()["error"].as_str()),
        (StatusCode::UNAUTHORIZED, Some("mcp_proxy_token_revoked"))
    );
    let _lease = crate::mcp::lease::Lease::new(&drive.paths, Source::Acp, "sess-1");
    drive.mcp.revoke_session(Source::Acp, "sess-1");
    assert_eq!(code(renew(old).await), (StatusCode::UNAUTHORIZED, "mcp_proxy_token_revoked".into()));
}

/// Renewal grace: a token an hour past its expiry renews, to a fresh token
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
    assert_eq!(
        verify_token_with_secret_at(&secret, &instance, &token, now).err(),
        gone,
        "it proxies nothing"
    );
    assert!(
        crate::mcp::verify_proxy_renewal_with_secret_at(&secret, &instance, &token, now).is_ok(),
        "the guard lets it renew"
    );
    let res = renew(caller.clone()).await.expect("renewed an hour past its expiry");
    let body: serde_json::Value = serde_json::from_str(&body_text(res).await).expect("json");
    let renewed = verify_token_with_secret_at(&secret, &instance, body["token"].as_str().expect("token"), now + 1).expect("a live token");
    assert_eq!(
        (renewed.session_id(), renewed.server_id(), renewed.nonce()),
        (caller.session_id(), caller.server_id(), caller.nonce())
    );

    let (token, caller) = expired(grace_ms + hour, &server.generation);
    assert_eq!(
        crate::mcp::verify_proxy_renewal_with_secret_at(&secret, &instance, &token, now).err(),
        gone,
        "the guard"
    );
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
    let revoked = ProxyCall {
        state: &state,
        caller: &caller,
    }
    .renew("example-memory", async {
        drive.mcp.revoke_session(Source::Acp, "sess-1");
        // The new token is issued a few milliseconds after the mark.
        tokio::time::sleep(Duration::from_millis(5)).await;
    })
    .await
    .expect_err("refused");
    assert_eq!(
        (revoked.status(), revoked.body()["error"].as_str()),
        (StatusCode::UNAUTHORIZED, Some("mcp_proxy_token_revoked"))
    );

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
    let ended = ProxyCall {
        state: &state,
        caller: &caller,
    }
    .renew("example-memory", async move { drop(lease) })
    .await
    .expect_err("refused");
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
    assert_eq!(ProxyCall { state: &state, caller: &ok }.authorize_and_load(id).expect("admitted").id, id);
    assert_eq!(
        code(ProxyCall { state: &state, caller: &ok }.authorize_and_load("example-other")),
        (StatusCode::FORBIDDEN, "mcp_proxy_server_mismatch".into())
    );
    let other_agent = caller("sess-1", "example-other-agent", id, &server.generation, now);
    assert_eq!(
        code(
            ProxyCall {
                state: &state,
                caller: &other_agent
            }
            .authorize_and_load(id)
        ),
        (StatusCode::FORBIDDEN, "mcp_proxy_agent_not_allowed".into())
    );
    let old_generation = caller("sess-1", "example-agent", id, "an-older-generation", now);
    assert_eq!(
        code(
            ProxyCall {
                state: &state,
                caller: &old_generation
            }
            .authorize_and_load(id)
        ),
        (StatusCode::UNAUTHORIZED, "mcp_proxy_token_revoked".into())
    );

    // Every slot taken: the next request is a 429.
    let held: Vec<_> = (0..crate::mcp::MAX_PROXY_CONCURRENCY)
        .map(|_| drive.mcp.proxy_permit(id).expect("slot"))
        .collect();
    let busy = ProxyCall { state: &state, caller: &ok }.admit(id).expect_err("busy");
    assert_eq!(
        (busy.status(), busy.body()["error"].as_str()),
        (StatusCode::TOO_MANY_REQUESTS, Some("mcp_proxy_busy"))
    );
    drop(held);
    assert!(ProxyCall { state: &state, caller: &ok }.admit(id).is_ok());

    drive.mcp.revoke_session(Source::Acp, "sess-1");
    assert_eq!(
        code(ProxyCall { state: &state, caller: &ok }.authorize_and_load(id)),
        (StatusCode::UNAUTHORIZED, "mcp_proxy_token_revoked".into())
    );

    let fresh = caller("sess-2", "example-agent", id, &server.generation, now);
    drive
        .mcp
        .store()
        .upsert(
            id,
            &McpServerUpdate {
                enabled: Some(false).into(),
                ..Default::default()
            },
        )
        .expect("disable");
    assert_eq!(
        code(
            ProxyCall {
                state: &state,
                caller: &fresh
            }
            .authorize_and_load(id)
        ),
        (StatusCode::FORBIDDEN, "mcp_server_disabled".into())
    );
    drive.mcp.store().remove(id).expect("remove");
    assert_eq!(
        code(
            ProxyCall {
                state: &state,
                caller: &fresh
            }
            .authorize_and_load(id)
        ),
        (StatusCode::NOT_FOUND, "mcp_server_not_found".into())
    );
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
            seen.iter()
                .all(|request| !request.contains("127.0.0.1") && !request.contains("localhost") && !request.contains("cccccccc")),
            "nothing for this computer reached the proxy: {seen:?}"
        );
        assert!(
            seen.iter().any(|request| request.contains("example.test")),
            "a server away from it went through it: {seen:?}"
        );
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
                (
                    StatusCode::OK,
                    [("content-type", "application/json")],
                    r#"{"jsonrpc":"2.0","id":1,"result":{}}"#,
                )
            }
        }),
    );
    let addr = spawn_stub(stub).await;
    let ping = || Some(Bytes::from_static(br#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#));
    for here in [format!("http://{addr}/mcp"), format!("http://localhost:{}/mcp", addr.port())] {
        let server = http_server("example-memory", here.clone(), vec![("Authorization", "Bearer example-proxy-cccccccc")]);
        let permit = drive.mcp.proxy_permit(&server.id).expect("a free slot");
        let res = forward_request(
            upstream(&state, &server, permit),
            Method::POST,
            &HeaderMap::new(),
            ping(),
            Duration::from_secs(5),
            ProxyLimits::default(),
        )
        .await
        .expect("proxied");
        assert_eq!(res.status(), StatusCode::OK, "{here}");
    }
    assert_eq!(
        *seen.lock().unwrap(),
        vec!["Bearer example-proxy-cccccccc".to_string(); 2],
        "the server on this computer got its credentials itself"
    );
    let away = http_server(
        "example-memory",
        "http://example.test/mcp".into(),
        vec![("Authorization", "Bearer example-away-dddddddd")],
    );
    let permit = drive.mcp.proxy_permit(&away.id).expect("a free slot");
    let _ = forward_request(
        upstream(&state, &away, permit),
        Method::POST,
        &HeaderMap::new(),
        ping(),
        Duration::from_secs(5),
        ProxyLimits::default(),
    )
    .await;
    behind_a_proxy::done();
}

/// A `stdio` server stored as `env` and a caller of each of two
/// sessions, through the proxy.
#[cfg(unix)]
struct Hosting {
    dir: tempfile::TempDir,
    drive: Arc<crate::Drive>,
    state: McpState,
    generation: String,
    leases: [crate::mcp::lease::Lease; 2],
}

#[cfg(unix)]
impl Hosting {
    const SECRET: &'static [u8] = b"test-secret-aaaaaaaaaaaaaaaaaaaa";

    fn new(env: &str, timeout_secs: u32) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let (_paths, drive) = crate::fake::drive(dir.path());
        let state = McpState { drive: Arc::clone(&drive) };
        let script = crate::mcp::host::test_support::write(dir.path());
        let create = McpServerUpdate {
            transport: Some(McpTransport::Stdio).into(),
            command: Some(script.to_string_lossy().into_owned()).into(),
            env: Some(env.to_string()).into(),
            timeout_secs: Some(Some(timeout_secs)),
            ..Default::default()
        };
        let (server, _) = drive.mcp.store().upsert("example-local", &create).expect("create");
        let leases = [
            crate::mcp::lease::Lease::new(&drive.paths, Source::Acp, "sess-1"),
            crate::mcp::lease::Lease::new(&drive.paths, Source::Acp, "sess-2"),
        ];
        Self {
            dir,
            drive,
            state,
            generation: server.generation,
            leases,
        }
    }

    /// A caller of session `sess-1` (0) or `sess-2` (1).
    fn caller(&self, session: usize) -> McpProxyCaller {
        let now = u64::try_from(now_ms()).expect("now");
        let session_id = ["sess-1", "sess-2"][session];
        let scope = TokenScope {
            source: Source::Acp,
            session_id,
            agent_id: "example-agent",
            server_id: "example-local",
            generation: &self.generation,
            nonce: self.leases[session].nonce(),
        };
        let token = mint_token_with_secret_at(Self::SECRET, "default", scope, now, Duration::from_secs(60)).expect("mint");
        verify_token_with_secret_at(Self::SECRET, "default", &token, now + 1).expect("verify")
    }

    fn named(sid: Option<&str>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Some(sid) = sid {
            headers.insert(HEADER_MCP_SESSION_ID, HeaderValue::from_str(sid).expect("sid"));
        }
        headers
    }

    fn post(&self, session: usize, sid: Option<&str>, body: Value) -> impl std::future::Future<Output = Result<Response, ApiError>> {
        proxy_post(
            State(self.state.clone()),
            self.caller(session),
            ApiPath("example-local".to_string()),
            Self::named(sid),
            Bytes::from(body.to_string()),
        )
    }

    fn delete(&self, session: usize, sid: &str) -> impl std::future::Future<Output = Result<Response, ApiError>> {
        proxy_delete(
            State(self.state.clone()),
            self.caller(session),
            ApiPath("example-local".to_string()),
            Self::named(Some(sid)),
        )
    }

    /// A new upstream session of `session`, and the `initialize` answer.
    async fn initialize(&self, session: usize) -> (String, String) {
        let started = self
            .post(
                session,
                None,
                json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26"}}),
            )
            .await
            .expect("started");
        assert_eq!(started.status(), StatusCode::OK);
        let sid = started
            .headers()
            .get(HEADER_MCP_SESSION_ID)
            .and_then(|v| v.to_str().ok())
            .expect("a session id")
            .to_string();
        (sid, body_text(started).await)
    }

    async fn call(&self, sid: &str, tool: &str, arguments: Value) -> Result<String, ApiError> {
        let answered = self
            .post(
                0,
                Some(sid),
                json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": tool, "arguments": arguments}}),
            )
            .await?;
        Ok(body_text(answered).await)
    }

    fn hosts(&self) -> &crate::mcp::host::StdioHosts {
        self.drive.mcp.stdio()
    }

    async fn until(&self, what: &str, done: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done(self) {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

#[cfg(unix)]
fn refusal<T: std::fmt::Debug>(result: Result<T, ApiError>) -> (StatusCode, String) {
    let err = result.expect_err("refused");
    (err.status(), err.body()["error"].as_str().unwrap_or_default().to_string())
}

/// A `stdio` server through the proxy: `initialize` starts and names its
/// process (its answer redacted, r1 T1), a request is answered as an
/// event stream with the stored variable it echoes redacted, a
/// notification is accepted, and the upstream session is the caller's
/// alone. `DELETE` ends it, and so does revoking the session.
#[cfg(unix)]
#[tokio::test]
async fn a_stdio_server_is_served_from_a_process_of_its_own() {
    const TOKEN: &str = "example-hosted-aaaaaaaa";
    let hosting = Hosting::new(&format!("EXAMPLE_TOKEN={TOKEN}\nEXAMPLE_INIT_ECHO=1"), 5);
    let (sid, init) = hosting.initialize(0).await;
    assert!(
        init.contains("example-local") && init.contains("[redacted]") && !init.contains(TOKEN),
        "{init}"
    );

    let accepted = hosting
        .post(0, Some(&sid), json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
        .await
        .expect("accepted");
    assert_eq!(accepted.status(), StatusCode::ACCEPTED);

    let echo = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "echo", "arguments": {}}});
    let answered = hosting.post(0, Some(&sid), echo.clone()).await.expect("answered");
    assert_eq!(
        answered.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some("text/event-stream")
    );
    let events = body_text(answered).await;
    assert!(events.contains("token [redacted]") && !events.contains(TOKEN), "{events}");

    // Someone else's session id is no session of theirs.
    assert_eq!(
        refusal(hosting.post(1, Some(&sid), echo.clone()).await),
        (StatusCode::NOT_FOUND, "mcp_session_not_found".into())
    );
    assert_eq!(
        refusal(hosting.post(0, None, echo.clone()).await),
        (StatusCode::BAD_REQUEST, "mcp_session_required".into())
    );
    assert_eq!(
        refusal(hosting.post(0, Some(&sid), json!([echo.clone()])).await),
        (StatusCode::BAD_REQUEST, "mcp_batch_unsupported".into())
    );
    let streamed = proxy_get(
        State(hosting.state.clone()),
        hosting.caller(0),
        ApiPath("example-local".to_string()),
        HeaderMap::new(),
    )
    .await;
    assert_eq!(streamed.expect_err("no stream").status(), StatusCode::METHOD_NOT_ALLOWED);

    // DELETE ends it.
    let closed = hosting.delete(0, &sid).await.expect("closed");
    assert_eq!(closed.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        refusal(hosting.post(0, Some(&sid), echo.clone()).await),
        (StatusCode::NOT_FOUND, "mcp_session_not_found".into())
    );
    assert_eq!(hosting.hosts().len(), 0);

    // Revoking the session ends its processes.
    let (sid, _) = hosting.initialize(0).await;
    assert_eq!(hosting.hosts().len(), 1);
    hosting.drive.mcp.revoke_session(Source::Acp, "sess-1");
    assert!(hosting.hosts().get(&sid).is_none());
    hosting.until("its process to go", |hosting| hosting.hosts().len() == 0).await;
}

/// r1 L3: a long number a hosted server echoes goes out as written,
/// redacted whole, not first read as a float that keeps its leading
/// digits.
#[cfg(unix)]
#[tokio::test]
async fn a_long_number_a_hosted_server_echoes_is_redacted_whole() {
    let hosting = Hosting::new("EXAMPLE_NUMBER=123456789012345678901234", 5);
    let (sid, _) = hosting.initialize(0).await;
    let events = hosting.call(&sid, "number", json!({})).await.expect("answered");
    assert!(events.contains("[redacted]") && !events.contains("12345678901234567"), "{events}");
}

/// r1 M1: what a hosted server says for one request is bounded as an
/// HTTP server's answer is: past the cap, its stream ends with an error.
#[cfg(unix)]
#[tokio::test]
async fn a_hosted_answer_past_the_size_cap_ends_its_stream_with_an_error() {
    let hosting = Hosting::new("EXAMPLE_TOKEN=example-hosted-aaaaaaaa", 5);
    let (sid, _) = hosting.initialize(0).await;
    let hosted = hosting.hosts().get(&sid).expect("running");
    let cases = [
        (
            json!(7),
            concat!(
                "event: message\n",
                r#"data: {"jsonrpc":"2.0","id":7,"error":{"code":-32603,"message":"the MCP server's answer is too large"}}"#,
                "\n\n",
            ),
        ),
        (
            json!("req-\"中文\""),
            concat!(
                "event: message\n",
                r#"data: {"jsonrpc":"2.0","id":"req-\"中文\"","error":{"code":-32603,"message":"the MCP server's answer is too large"}}"#,
                "\n\n",
            ),
        ),
        (
            Value::Null,
            concat!(
                "event: message\n",
                r#"data: {"jsonrpc":"2.0","id":null,"error":{"code":-32603,"message":"the MCP server's answer is too large"}}"#,
                "\n\n",
            ),
        ),
    ];
    for (idx, (id, expected_event)) in cases.into_iter().enumerate() {
        let marker = hosting.dir.path().join(format!("flooded-{idx}"));
        let flood = json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": "flood", "arguments": {"count": 20, "size": 10 * 1024, "marker": marker}}});
        let answers = hosted.exchange(&flood).await.expect("sent");
        let limits = ProxyLimits {
            max_response_bytes: 64 * 1024,
            ..ProxyLimits::default()
        };
        let events = StdioEvents {
            id,
            redactor: hosted_redactor(&hosting.state, &hosted),
            permit: hosting.drive.mcp.proxy_permit("example-local").expect("a slot"),
            server_id: "example-local".into(),
            idle: Duration::from_secs(10),
            limits,
        };
        let body = gotcha::axum::body::to_bytes(events.stream(answers), 1 << 20).await.expect("body");
        let text = String::from_utf8_lossy(&body);
        assert!(text.len() < 64 * 1024 + 20 * 1024, "{}", text.len());
        let last_event = text
            .strip_suffix("\n\n")
            .expect("SSE trailing blank line")
            .rsplit("\n\n")
            .next()
            .expect("last SSE event");
        assert_eq!(format!("{last_event}\n\n"), expected_event);
        hosting.until("flood to finish", |_| marker.exists()).await;
        // Drain any remaining flood notifications before the next request opens.
        let _ = hosting.call(&sid, "echo", json!({})).await.expect("drained");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_hosted_request_that_times_out_ends_its_stream_with_an_error() {
    let hosting = Hosting::new("EXAMPLE_TOKEN=example-hosted-aaaaaaaa", 5);
    let (sid, _) = hosting.initialize(0).await;
    let hosted = hosting.hosts().get(&sid).expect("running");
    let cases = [
        (
            json!(7),
            concat!(
                "event: message\n",
                r#"data: {"jsonrpc":"2.0","id":7,"error":{"code":-32603,"message":"the MCP server did not answer in time"}}"#,
                "\n\n",
            ),
        ),
        (
            json!("req-\"中文\""),
            concat!(
                "event: message\n",
                r#"data: {"jsonrpc":"2.0","id":"req-\"中文\"","error":{"code":-32603,"message":"the MCP server did not answer in time"}}"#,
                "\n\n",
            ),
        ),
        (
            Value::Null,
            concat!(
                "event: message\n",
                r#"data: {"jsonrpc":"2.0","id":null,"error":{"code":-32603,"message":"the MCP server did not answer in time"}}"#,
                "\n\n",
            ),
        ),
    ];
    for (id, expected) in cases {
        let silent = json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": "silent", "arguments": {}}});
        let answers = hosted.exchange(&silent).await.expect("sent");
        let events = StdioEvents {
            id,
            redactor: hosted_redactor(&hosting.state, &hosted),
            permit: hosting.drive.mcp.proxy_permit("example-local").expect("a slot"),
            server_id: "example-local".into(),
            idle: Duration::from_millis(50),
            limits: ProxyLimits::default(),
        };
        let body = gotcha::axum::body::to_bytes(events.stream(answers), 1 << 20).await.expect("body");
        assert_eq!(String::from_utf8_lossy(&body), expected);
    }
}

/// r1 M2: a `DELETE` whose client goes before it is done still stops the
/// process group, a member that ignores `SIGTERM` included.
#[cfg(unix)]
#[tokio::test]
async fn a_delete_cut_short_still_stops_the_whole_group() {
    let hosting = Hosting::new("EXAMPLE_TOKEN=example-hosted-aaaaaaaa", 5);
    let (sid, _) = hosting.initialize(0).await;
    let pidfile = hosting.dir.path().join("stubborn.pid");
    hosting.call(&sid, "stubborn", json!({"pidfile": pidfile})).await.expect("spawned");
    let stubborn: i32 = std::fs::read_to_string(&pidfile).expect("pid").trim().parse().expect("pid");
    let cut = tokio::time::timeout(Duration::from_millis(300), hosting.delete(0, &sid)).await;
    assert!(cut.is_err(), "the client went first");
    hosting.until("its group to go", |hosting| hosting.hosts().len() == 0).await;
    // SAFETY: signal 0 only asks whether the pid the test's server wrote down exists.
    assert!(unsafe { libc::kill(stubborn, 0) } != 0, "SIGKILLed after the grace");
}

/// r1 L4, L5: a hosted server gets its own time to start, past the
/// server's timeout; one whose client went before it answered is
/// stopped, no client of it left.
#[cfg(unix)]
#[tokio::test]
async fn a_slow_start_is_waited_for_and_one_its_client_left_is_stopped() {
    let hosting = Hosting::new("EXAMPLE_TOKEN=example-hosted-aaaaaaaa\nEXAMPLE_INIT_DELAY=1.5", 1);
    let (sid, _) = hosting.initialize(0).await;
    let initialize = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26"}});
    let cut = tokio::time::timeout(Duration::from_millis(300), hosting.post(0, None, initialize)).await;
    assert!(cut.is_err(), "the client went first");
    hosting.until("the one it left to go", |hosting| hosting.hosts().len() == 1).await;
    assert!(hosting.hosts().get(&sid).is_some(), "the other goes on");
}

/// r1 M4: a process of a server changed since it started is gone for its
/// client, and stopped; what it says until then is redacted against what
/// it was started with, gone from the store though that is.
#[cfg(unix)]
#[tokio::test]
async fn a_process_of_a_changed_server_is_gone_for_its_client() {
    let hosting = Hosting::new("EXAMPLE_TOKEN=example-hosted-aaaaaaaa", 5);
    let (sid, _) = hosting.initialize(0).await;
    let hosted = hosting.hosts().get(&sid).expect("running");
    // Changed in the store as nothing of this server's own changes it.
    let change = McpServerUpdate {
        env: Some("EXAMPLE_TOKEN=example-hosted-bbbbbbbb".into()).into(),
        ..Default::default()
    };
    hosting.drive.mcp.store().upsert("example-local", &change).expect("changed");
    let _ = hosting.drive.mcp.refresh_secrets();
    assert_eq!(
        hosted_redactor(&hosting.state, &hosted).redact("token example-hosted-aaaaaaaa"),
        "token [redacted]"
    );
    assert_eq!(
        refusal(hosting.call(&sid, "echo", json!({})).await),
        (StatusCode::NOT_FOUND, "mcp_session_not_found".into())
    );
    hosting.until("it to be stopped", |hosting| hosting.hosts().len() == 0).await;
    let (sid, _) = hosting.initialize(0).await;
    let events = hosting.call(&sid, "echo", json!({})).await.expect("answered");
    assert!(events.contains("token [redacted]") && !events.contains("bbbbbbbb"), "{events}");
}

/// r1 M4 (P5): starting processes while the server's environment changes
/// over and over never leaves one running the environment it had.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn starts_racing_changes_leave_no_process_of_an_old_environment() {
    let hosting = Arc::new(Hosting::new("EXAMPLE_TOKEN=example-race-0", 5));
    for round in 1..=20 {
        let put = {
            let state = hosting.state.clone();
            tokio::spawn(async move {
                let change = McpServerUpdate {
                    env: Some(format!("EXAMPLE_TOKEN=example-race-{round}")).into(),
                    ..Default::default()
                };
                let primary = crate::mcp::routes::McpCaller::primary();
                crate::mcp::routes::put_mcp_server(
                    State(state),
                    primary,
                    ApiPath("example-local".into()),
                    droppen_http::extract::ApiJson(change),
                )
                .await
                .expect("changed");
            })
        };
        let initialize = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26"}});
        let _ = hosting.post(round % 2, None, initialize).await;
        put.await.expect("joined");
        let stored = hosting.drive.mcp.store().get("example-local").expect("server");
        for one in hosting.hosts().running() {
            assert!(one.runs(&stored), "round {round}: a process of an old environment runs on");
        }
    }
}

#[cfg(unix)]
mod lease_retire;
