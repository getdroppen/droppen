use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

mod wire;

use futures_util::stream;
use gotcha::axum::body::{Body, Bytes};
use gotcha::axum::http::{HeaderMap, StatusCode};
use gotcha::axum::response::Response;
use gotcha::axum::routing::any;
use gotcha::axum::Router;
use serde_json::json;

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
                assert_eq!(headers.get("authorization").and_then(|v| v.to_str().ok()), Some("Bearer rhm1.stub-token"));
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
                                .body(Body::from(format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"ok\":\"fast\"}}}}")))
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
    assert!(
        pos_fast < pos_slow,
        "concurrent dispatch lets fast call finish before slow SSE call: {lines:?}"
    );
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
    BridgeConfig::new(
        format!("http://{addr}/api/mcp-proxy/example-memory"),
        token.into(),
        Duration::from_secs(5),
    )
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
    let stub = Router::new().route(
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
        assert!(
            !value.to_string().contains("rhm1.secret-bridge-token"),
            "bridge token must be scrubbed: {value}"
        );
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
    assert!(
        waiting["error"]["message"].as_str().unwrap_or("").contains("next attempt in"),
        "{waiting}"
    );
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
    tokio::time::timeout(Duration::from_secs(10), bridge)
        .await
        .expect("ends")
        .expect("joins")
        .expect("bridge ok");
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
    crate::mcp::mint_proxy_token_with_secret_at(
        b"test-secret-aaaaaaaaaaaaaaaaaaaa",
        "default",
        scope,
        now - age_ms,
        Duration::from_millis(ttl_ms),
    )
    .expect("mint")
}

/// A bridge reading lines from the returned sender, writing to the
/// returned buffer.
fn start_bridge(
    config: BridgeConfig,
) -> (
    mpsc::Sender<std::io::Result<StdinLine>>,
    SharedBuf,
    tokio::task::JoinHandle<Result<(), String>>,
) {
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
        headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .trim_start_matches("Bearer ")
            .to_string()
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
    tx.send(Ok(line(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#)))
        .await
        .expect("send");
    assert_eq!(
        answer_to(&out, 1).await["result"]["echo"],
        "[redacted]",
        "the renewed token is scrubbed too"
    );
    drop(tx);
    tokio::time::timeout(Duration::from_secs(10), bridge)
        .await
        .expect("ends")
        .expect("joins")
        .expect("bridge ok");

    let bearers = bearers.lock().unwrap().clone();
    assert_eq!(
        bearers[0],
        ("renew".to_string(), first.clone()),
        "the renewal carries the old token: {bearers:?}"
    );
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
                        Response::builder()
                            .status(status)
                            .header("content-type", "application/json")
                            .body(Body::from(body))
                            .unwrap()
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

    tx.send(Ok(line(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#)))
        .await
        .expect("send");
    let refused = answer_to(&out, 1).await;
    assert_eq!(refused["error"]["code"], -32005, "{refused}");
    let message = refused["error"]["message"].as_str().unwrap_or("");
    assert!(
        message.contains("mcp_proxy_token_expired") && message.contains("Droppen revoked it"),
        "{message}"
    );
    assert!(!message.contains("next turn"), "a revoked token starts nothing anew: {message}");
    assert_eq!(renewals.load(Ordering::SeqCst), 3, "the call renewed once itself");
    drop(tx);
    tokio::time::timeout(Duration::from_secs(10), bridge)
        .await
        .expect("ends")
        .expect("joins")
        .expect("bridge ok");
}

/// A wall clock by which no token is due for renewal: the background
/// renewal sleeps, as in a machine that woke and has not looked yet.
fn not_yet() -> u64 {
    0
}

/// An answer of `status` with `body`.
fn answer(status: StatusCode, body: String) -> Response<Body> {
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(Body::from(body))
        .unwrap()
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
        headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .trim_start_matches("Bearer ")
            .to_string()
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
                        answer(
                            StatusCode::OK,
                            json!({ "jsonrpc": "2.0", "id": id, "result": { "ok": true } }).to_string(),
                        )
                    }
                }
            }),
        );
    let addr = spawn(stub).await;
    let mut config = config_for(addr, &first);
    config.clock = not_yet;
    let (tx, out, bridge) = start_bridge(config);
    for id in [1, 2] {
        tx.send(Ok(line(&format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/list"}}"#))))
            .await
            .expect("send");
    }
    for id in [1, 2] {
        let answered = answer_to(&out, id).await;
        assert_eq!(answered["result"]["ok"], true, "{answered}");
    }
    drop(tx);
    tokio::time::timeout(Duration::from_secs(10), bridge)
        .await
        .expect("ends")
        .expect("joins")
        .expect("bridge ok");

    let seen = seen.lock().unwrap().clone();
    let count = |kind: &str, token: &str| seen.iter().filter(|(k, t)| k == kind && t == token).count();
    assert_eq!(count("renew", &first), 1, "one renewal for both calls: {seen:?}");
    assert_eq!(seen.iter().filter(|(kind, _)| kind == "renew").count(), 1, "{seen:?}");
    assert_eq!(
        (count("call", &first), count("call", &second)),
        (2, 2),
        "each made once more, with the new token: {seen:?}"
    );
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
        (
            (StatusCode::UNAUTHORIZED, refusal("mcp_proxy_token_expired")),
            &["more than 72 hours ago", "next turn starts it anew"],
            &[],
            1,
        ),
        (
            (StatusCode::UNAUTHORIZED, refusal("mcp_proxy_token_revoked")),
            &["Droppen revoked it"],
            &["next turn"],
            1,
        ),
        (
            (StatusCode::FORBIDDEN, refusal("mcp_server_disabled")),
            &["renewing it was refused (HTTP 403 mcp_server_disabled)"],
            &["next turn", "tries again"],
            1,
        ),
        (
            (StatusCode::SERVICE_UNAVAILABLE, String::new()),
            &["renewing it failed (HTTP 503)", "the next call tries again"],
            &["next turn"],
            1,
        ),
        // Renewed, and the call refused again all the same.
        ((StatusCode::OK, renewed), &["its token has expired"], &["next turn", "renewing"], 2),
    ];
    let (mut made, mut asked) = (0, 0);
    for (n, (renewal, says, never, tries)) in cases.into_iter().enumerate() {
        *next.lock().unwrap() = renewal;
        let id = i64::try_from(n).expect("id") + 1;
        tx.send(Ok(line(&format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/list"}}"#))))
            .await
            .expect("send");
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
    tokio::time::timeout(Duration::from_secs(10), bridge)
        .await
        .expect("ends")
        .expect("joins")
        .expect("bridge ok");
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
        (
            json!({ "error": "mcp_proxy_token_invalid" }).to_string(),
            -32005,
            "(mcp_proxy_token_invalid)",
        ),
        (
            json!({ "error": "mcp_proxy_token_revoked" }).to_string(),
            -32005,
            "(mcp_proxy_token_revoked)",
        ),
        (String::new(), -32001, "authentication or access failed (HTTP 401)"),
    ];
    for (n, (body, code, says)) in cases.into_iter().enumerate() {
        *refusal.lock().unwrap() = body;
        let id = i64::try_from(n).expect("id") + 1;
        tx.send(Ok(line(&format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/list"}}"#))))
            .await
            .expect("send");
        let refused = answer_to(&out, id).await;
        assert_eq!(refused["error"]["code"], code, "{refused}");
        let message = refused["error"]["message"].as_str().unwrap_or("");
        assert!(message.contains(says) && !message.contains("expired"), "{message}");
        assert_eq!(calls.load(Ordering::SeqCst), n + 1, "call {id} made once");
    }
    assert_eq!(renewals.load(Ordering::SeqCst), 0, "nothing renewed");
    drop(tx);
    tokio::time::timeout(Duration::from_secs(10), bridge)
        .await
        .expect("ends")
        .expect("joins")
        .expect("bridge ok");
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
    tokio::time::timeout(Duration::from_secs(10), bridge)
        .await
        .expect("ends")
        .expect("joins")
        .expect("bridge ok");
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
    tx.send(Ok(line(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#,
    )))
    .await
    .expect("send");
    let failed = answer_to(&out, 1).await;
    assert_eq!(failed["error"]["code"], -32004, "{failed}");
    assert!(started.elapsed() < Duration::from_secs(4), "{:?}", started.elapsed());
    drop(tx);
    tokio::time::timeout(Duration::from_secs(10), bridge)
        .await
        .expect("ends")
        .expect("joins")
        .expect("bridge ok");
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
    tx.send(Ok(line(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)))
        .await
        .expect("send");
    tx.send(Ok(line(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#)))
        .await
        .expect("send");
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

#[test]
fn file_mode_loads_0600_config_and_rejects_loose_missing_and_mismatched_entries() {
    use droppen_base::process_env::{MCP_CONFIG_ENV, MCP_SERVER_ENV};

    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_path = dir.path().join("codex-shim.json");
    let payload = json!({
        "url": "http://127.0.0.1:4800",
        "token": "rha1.agent-bus",
        "servers": {
            "sample-memory": {
                "url": "http://127.0.0.1:4800/api/mcp-proxy/sample-memory",
                "token": "rhm1.startup-token"
            },
            "mismatched": {
                "url": "http://127.0.0.1:4800/api/mcp-proxy/other-server",
                "token": "rhm1.other-token"
            }
        }
    });
    droppen_base::fsutil::write_private(&cfg_path, serde_json::to_vec(&payload).unwrap().as_slice())
        .expect("write 0600");

    let path_str = cfg_path.to_string_lossy().into_owned();
    let cfg = BridgeConfig::from_lookup(|k| match k {
        k if k == MCP_CONFIG_ENV => Some(path_str.clone()),
        k if k == MCP_SERVER_ENV => Some("sample-memory".to_string()),
        _ => None,
    })
    .expect("0600 file loads");
    assert_eq!(cfg.server_name, "sample-memory");
    assert_eq!(cfg.url, "http://127.0.0.1:4800/api/mcp-proxy/sample-memory");
    assert_eq!(cfg.token, "rhm1.startup-token");
    assert!(cfg.file_source().is_some());

    // Missing DROPPEN_MCP_SERVER is refused.
    let err = BridgeConfig::from_lookup(|k| (k == MCP_CONFIG_ENV).then(|| path_str.clone()))
        .expect_err("missing server env");
    assert!(err.contains(MCP_SERVER_ENV), "{err}");

    // Missing server entry is refused.
    let err = BridgeConfig::from_lookup(|k| match k {
        k if k == MCP_CONFIG_ENV => Some(path_str.clone()),
        k if k == MCP_SERVER_ENV => Some("no-such-server".to_string()),
        _ => None,
    })
    .expect_err("missing server entry");
    assert!(err.contains("no-such-server"), "{err}");

    // URL target mismatch against DROPPEN_MCP_SERVER is refused.
    let err = BridgeConfig::from_lookup(|k| match k {
        k if k == MCP_CONFIG_ENV => Some(path_str.clone()),
        k if k == MCP_SERVER_ENV => Some("mismatched".to_string()),
        _ => None,
    })
    .expect_err("mismatched server id");
    assert!(err.contains("does not match"), "{err}");

    // Deterministic Codex collision aliases (`<id>-droppen` and `<id>-droppen-<n>`)
    // are accepted and map to the canonical proxy target, while unrelated suffixes
    // remain refused.
    let alias_path = dir.path().join("codex-alias.json");
    let alias_payload = serde_json::json!({
        "servers": {
            "sample-memory-droppen": {
                "url": "http://127.0.0.1:4800/api/mcp-proxy/sample-memory",
                "token": "rhm1.alias-1"
            },
            "sample-memory-droppen-2": {
                "url": "http://127.0.0.1:4800/api/mcp-proxy/sample-memory",
                "token": "rhm1.alias-2"
            },
            "sample-memory-other": {
                "url": "http://127.0.0.1:4800/api/mcp-proxy/sample-memory",
                "token": "rhm1.alias-3"
            },
            "sample-memory-droppen-abc": {
                "url": "http://127.0.0.1:4800/api/mcp-proxy/sample-memory",
                "token": "rhm1.bad-num"
            }
        }
    });
    droppen_base::fsutil::write_private_reporting_path(&alias_path, alias_payload.to_string().as_bytes())
        .expect("write 0600 alias");
    let alias_str = alias_path.to_string_lossy().to_string();
    for (alias, expected_tok) in [("sample-memory-droppen", "rhm1.alias-1"), ("sample-memory-droppen-2", "rhm1.alias-2")] {
        let cfg = BridgeConfig::from_lookup(|k| match k {
            k if k == MCP_CONFIG_ENV => Some(alias_str.clone()),
            k if k == MCP_SERVER_ENV => Some(alias.to_string()),
            _ => None,
        })
        .expect("valid droppen alias loads");
        assert_eq!(cfg.server_name, "sample-memory");
        assert_eq!(cfg.token, expected_tok);
    }
    for bad in ["sample-memory-other", "sample-memory-droppen-abc"] {
        let err = BridgeConfig::from_lookup(|k| match k {
            k if k == MCP_CONFIG_ENV => Some(alias_str.clone()),
            k if k == MCP_SERVER_ENV => Some(bad.to_string()),
            _ => None,
        })
        .expect_err("unrelated alias suffix must be refused");
        assert!(err.contains("does not match"), "{bad}: {err}");
    }

    // Loose permissions (0644) and symlinks are rejected on Unix.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let link_path = dir.path().join("link-claude-shim.json");
        std::os::unix::fs::symlink(&cfg_path, &link_path).expect("create symlink");
        let link_str = link_path.to_string_lossy().to_string();
        let err = BridgeConfig::from_lookup(|k| match k {
            k if k == MCP_CONFIG_ENV => Some(link_str.clone()),
            k if k == MCP_SERVER_ENV => Some("sample-memory".to_string()),
            _ => None,
        })
        .expect_err("symlink must be rejected by O_NOFOLLOW");
        assert!(
            err.contains("symlink") || err.contains("too many") || err.contains("loop") || err.contains("open"),
            "{err}"
        );

        std::fs::set_permissions(&cfg_path, std::fs::Permissions::from_mode(0o644)).expect("chmod 644");
        let err = BridgeConfig::from_lookup(|k| match k {
            k if k == MCP_CONFIG_ENV => Some(path_str.clone()),
            k if k == MCP_SERVER_ENV => Some("sample-memory".to_string()),
            _ => None,
        })
        .expect_err("0644 must be rejected");
        assert!(err.contains("644"), "{err}");
    }
}

#[tokio::test]
async fn file_mode_reloads_rebound_token_once_on_401_revoked_and_refuses_true_revocation() {
    use droppen_base::process_env::{MCP_CONFIG_ENV, MCP_SERVER_ENV};

    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_path = dir.path().join("codex-shim.json");
    let startup_token = "rhm1.startup-secret-aaaa";
    let formal_token = "rhm1.formal-secret-bbbb";

    let accept_formal_only = Arc::new(AtomicBool::new(false));
    let seen_tokens = Arc::new(Mutex::new(Vec::<String>::new()));
    let stub = Router::new().route(
        "/api/mcp-proxy/example-memory",
        any({
            let accept_formal_only = Arc::clone(&accept_formal_only);
            let seen_tokens = Arc::clone(&seen_tokens);
            move |headers: gotcha::axum::http::HeaderMap, body: Bytes| {
                let accept_formal_only = Arc::clone(&accept_formal_only);
                let seen_tokens = Arc::clone(&seen_tokens);
                async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    seen_tokens.lock().unwrap().push(auth.clone());
                    let msg: Value = serde_json::from_slice(&body).unwrap_or_default();
                    let expected = if accept_formal_only.load(Ordering::SeqCst) {
                        format!("Bearer {formal_token}")
                    } else {
                        format!("Bearer {startup_token}")
                    };
                    if auth != expected {
                        return Response::builder()
                            .status(StatusCode::UNAUTHORIZED)
                            .header("content-type", "application/json")
                            .body(Body::from(
                                json!({
                                    "error": "mcp_proxy_token_revoked",
                                    "hint": format!("revoked {startup_token} and {formal_token}")
                                })
                                .to_string(),
                            ))
                            .unwrap();
                    }
                    Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "application/json")
                        .body(Body::from(
                            json!({"jsonrpc": "2.0", "id": msg["id"], "result": {"ok": true}}).to_string(),
                        ))
                        .unwrap()
                }
            }
        }),
    );
    let addr = spawn(stub).await;
    let proxy_url = format!("http://{addr}/api/mcp-proxy/example-memory");
    let write_cfg = |token: &str| {
        let payload = json!({
            "servers": {
                "example-memory": { "url": proxy_url, "token": token }
            }
        });
        droppen_base::fsutil::write_private(&cfg_path, serde_json::to_vec(&payload).unwrap().as_slice())
            .expect("write 0600");
    };
    write_cfg(startup_token);

    let path_str = cfg_path.to_string_lossy().into_owned();
    let cfg = BridgeConfig::from_lookup(|k| match k {
        k if k == MCP_CONFIG_ENV => Some(path_str.clone()),
        k if k == MCP_SERVER_ENV => Some("example-memory".to_string()),
        _ => None,
    })
    .expect("load file config");

    let (tx, rx) = mpsc::channel(8);
    let out = SharedBuf::default();
    let out_reader = out.clone();
    let handle = tokio::spawn(serve_lines(rx, out, cfg, MAX_CONCURRENT_REQUESTS));

    // 1. Initialize succeeds under startup token.
    tx.send(Ok(line(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while out_reader.lines().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("initialize answered");
    assert_eq!(out_reader.lines()[0]["result"]["ok"], true);

    // 2. Rebind config file to formal token & revoke startup token on proxy.
    write_cfg(formal_token);
    accept_formal_only.store(true, Ordering::SeqCst);

    // 3. Tool call hits 401 mcp_proxy_token_revoked, reloads file once, succeeds!
    tx.send(Ok(line(r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"ping"}}"#)))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while out_reader.lines().len() < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("rebound tool call answered");
    assert_eq!(out_reader.lines()[1]["id"], 2);
    assert_eq!(out_reader.lines()[1]["result"]["ok"], true);

    // 4. Now genuinely revoke while the config file still holds the SAME formal_token:
    // reload_rebound_token must see `token == held` and refuse without retrying the proxy.
    let before_revoke = seen_tokens.lock().unwrap().len();
    accept_formal_only.store(false, Ordering::SeqCst);
    tx.send(Ok(line(r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"ping"}}"#)))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while out_reader.lines().len() < 3 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("revoked tool call answered");
    let err_line = &out_reader.lines()[2];
    assert_eq!(err_line["id"], 3);
    assert_eq!(err_line["error"]["code"], -32005);
    let msg = err_line["error"]["message"].as_str().unwrap_or("");
    assert!(msg.contains("mcp_proxy_token_revoked"), "{msg}");
    assert!(!msg.contains(startup_token) && !msg.contains(formal_token), "tokens leaked: {msg}");
    assert_eq!(
        seen_tokens.lock().unwrap().len(),
        before_revoke + 1,
        "unchanged revoked token in config file must not trigger a retry"
    );

    drop(tx);
    handle.await.expect("join").expect("bridge exit ok");
    let tokens = seen_tokens.lock().unwrap();
    assert!(tokens.iter().any(|t| t == &format!("Bearer {startup_token}")));
    assert!(tokens.iter().any(|t| t == &format!("Bearer {formal_token}")));
}

#[tokio::test]
async fn file_mode_renewal_stops_after_one_request_when_revoked_file_token_is_unchanged() {
    use droppen_base::process_env::{MCP_CONFIG_ENV, MCP_SERVER_ENV};

    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_path = dir.path().join("codex-shim.json");
    let revoked_token = proxy_token(3_000, 4_000);
    let renew_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let stub = Router::new().route(
        "/api/mcp-proxy/example-memory/token",
        any({
            let renew_hits = Arc::clone(&renew_hits);
            move || {
                let renew_hits = Arc::clone(&renew_hits);
                async move {
                    renew_hits.fetch_add(1, Ordering::SeqCst);
                    answer(StatusCode::UNAUTHORIZED, json!({ "error": "mcp_proxy_token_revoked" }).to_string())
                }
            }
        }),
    );
    let addr = spawn(stub).await;
    let proxy_url = format!("http://{addr}/api/mcp-proxy/example-memory");
    let payload = json!({
        "servers": {
            "example-memory": { "url": proxy_url, "token": revoked_token }
        }
    });
    droppen_base::fsutil::write_private(&cfg_path, serde_json::to_vec(&payload).unwrap().as_slice()).expect("write 0600");

    let path_str = cfg_path.to_string_lossy().into_owned();
    let mut cfg = BridgeConfig::from_lookup(|k| match k {
        k if k == MCP_CONFIG_ENV => Some(path_str.clone()),
        k if k == MCP_SERVER_ENV => Some("example-memory".to_string()),
        _ => None,
    })
    .expect("load file config");
    cfg.clock_step = Duration::from_millis(10);
    cfg.renew_retry = Duration::from_millis(10);

    let (tx, _out, bridge) = start_bridge(cfg);
    until("one renewal attempted", || renew_hits.load(Ordering::SeqCst) >= 1).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        renew_hits.load(Ordering::SeqCst),
        1,
        "keep_token_fresh must stop instead of spinning when the config file still holds the same revoked token"
    );
    drop(tx);
    tokio::time::timeout(Duration::from_secs(5), bridge)
        .await
        .expect("bridge exits")
        .expect("join")
        .expect("bridge ok");
}
