use super::*;
use std::sync::atomic::AtomicUsize;

type RecordedPosts = Arc<Mutex<Vec<(Option<String>, String)>>>;

fn raw_stdout(out: &SharedBuf) -> String {
    String::from_utf8(out.0.lock().expect("lock").clone()).expect("stdout is utf-8")
}

async fn run_raw(lines: Vec<StdinLine>, config: BridgeConfig, max_concurrent: usize) -> (Result<(), String>, String) {
    let (tx, rx) = mpsc::channel(16);
    for item in lines {
        tx.send(Ok(item)).await.expect("send");
    }
    drop(tx);
    let out = SharedBuf::default();
    let result = tokio::time::timeout(Duration::from_secs(20), serve_lines(rx, out.clone(), config, max_concurrent))
        .await
        .expect("the bridge finishes");
    (result, raw_stdout(&out))
}

#[tokio::test]
async fn parse_errors_wire_format() {
    let addr = spawn(Router::new()).await;
    let (result, raw) = run_raw(
        vec![StdinLine::TooLong, StdinLine::InvalidUtf8, line("{not-json")],
        config_for(addr, "rhm1.wire-test-token"),
        MAX_CONCURRENT_REQUESTS,
    )
    .await;
    result.expect("bridge ok");

    let expected = format!(
        concat!(
            r#"{{"jsonrpc":"2.0","id":null,"error":{{"code":-32700,"message":"request exceeds {limit} byte limit"}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":null,"error":{{"code":-32700,"message":"request is not valid UTF-8"}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":null,"error":{{"code":-32700,"message":"invalid JSON: key must be a string at line 1 column 2"}}}}"#,
            "\n",
        ),
        limit = MAX_LINE_BYTES,
    );
    assert_eq!(raw, expected);
}

#[tokio::test]
async fn upstream_error_responses_wire_format_and_redaction() {
    let token = "rhm1.wire-test-token";
    let stub = Router::new().route(
        "/api/mcp-proxy/example-memory",
        any(move || async move {
            Response::builder()
                .status(StatusCode::INTERNAL_SERVER_ERROR)
                .header("content-type", "text/plain")
                .body(Body::from(format!(r#"upstream "quoted" failure with {token}"#)))
                .unwrap()
        }),
    );
    let addr = spawn(stub).await;
    let (result, raw) = run_raw(
        vec![
            line(r#"{"jsonrpc":"2.0","id":7,"method":"tools/list"}"#),
            line(r#"{"jsonrpc":"2.0","id":"req-1","method":"tools/list"}"#),
            line(r#"{"jsonrpc":"2.0","id":null,"method":"tools/list"}"#),
            line(&format!(
                r#"[{{"jsonrpc":"2.0","id":10,"method":"tools/list"}},{{"jsonrpc":"2.0","id":"batch-{token}","method":"tools/list"}}]"#
            )),
        ],
        config_for(addr, token),
        1,
    )
    .await;
    result.expect("bridge ok");

    let msg = r#"MCP server \"example-memory\" upstream error (HTTP 500): upstream \"quoted\" failure with [redacted]"#;
    let expected = format!(
        concat!(
            r#"{{"jsonrpc":"2.0","id":7,"error":{{"code":-32003,"message":"{msg}"}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":"req-1","error":{{"code":-32003,"message":"{msg}"}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":null,"error":{{"code":-32003,"message":"{msg}"}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":10,"error":{{"code":-32003,"message":"{msg}"}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":"batch-[redacted]","error":{{"code":-32003,"message":"{msg}"}}}}"#,
            "\n",
        ),
        msg = msg,
    );
    assert_eq!(raw, expected);
}

#[tokio::test]
async fn session_recovery_reinitialize_and_initialized_notification_wire_bytes() {
    let posts: RecordedPosts = Arc::default();
    let initializes = Arc::new(AtomicUsize::new(0));
    let stub = Router::new().route(
        "/api/mcp-proxy/example-memory",
        any({
            let posts = Arc::clone(&posts);
            let initializes = Arc::clone(&initializes);
            move |method: gotcha::axum::http::Method, headers: HeaderMap, body: Bytes| {
                let posts = Arc::clone(&posts);
                let initializes = Arc::clone(&initializes);
                async move {
                    let sid = headers.get("mcp-session-id").and_then(|v| v.to_str().ok()).map(str::to_string);
                    if method == gotcha::axum::http::Method::DELETE {
                        return Response::builder().status(StatusCode::NO_CONTENT).body(Body::empty()).unwrap();
                    }
                    let raw_body = String::from_utf8(body.to_vec()).expect("utf-8 body");
                    posts.lock().unwrap().push((sid.clone(), raw_body));
                    let req: Value = serde_json::from_slice(&body).expect("json body");
                    match req["method"].as_str().unwrap_or("") {
                        "initialize" => {
                            let n = initializes.fetch_add(1, Ordering::SeqCst) + 1;
                            Response::builder()
                                .status(StatusCode::OK)
                                .header("content-type", "application/json")
                                .header("mcp-session-id", format!("sid-{n}"))
                                .body(Body::from(format!(
                                    r#"{{"jsonrpc":"2.0","id":{},"result":{{"protocolVersion":"2025-03-26"}}}}"#,
                                    req["id"]
                                )))
                                .unwrap()
                        }
                        "notifications/initialized" => Response::builder().status(StatusCode::ACCEPTED).body(Body::empty()).unwrap(),
                        _ if sid.as_deref() == Some("sid-1") => Response::builder().status(StatusCode::NOT_FOUND).body(Body::empty()).unwrap(),
                        _ => Response::builder()
                            .status(StatusCode::OK)
                            .header("content-type", "application/json")
                            .body(Body::from(format!(r#"{{"jsonrpc":"2.0","id":{},"result":{{"tools":[]}}}}"#, req["id"])))
                            .unwrap(),
                    }
                }
            }
        }),
    );
    let addr = spawn(stub).await;

    let init_line = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{"experimental":{"flag":true}},"clientInfo":{"name":"test-client","version":"1.0"}}}"#;
    let tools_line = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#;
    let (result, raw) = run_raw(vec![line(init_line), line(tools_line)], config_for(addr, "rhm1.wire-test-token"), 1).await;
    result.expect("bridge ok");

    let recorded = posts.lock().unwrap().clone();
    let expected_reinit = r#"{"jsonrpc":"2.0","id":"droppen-mcp-bridge-reinitialize","method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{"experimental":{"flag":true}},"clientInfo":{"name":"test-client","version":"1.0"}}}"#;
    let expected_posts = vec![
        (None, init_line.to_string()),
        (Some("sid-1".to_string()), tools_line.to_string()),
        (None, expected_reinit.to_string()),
        (
            Some("sid-2".to_string()),
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#.to_string(),
        ),
        (Some("sid-2".to_string()), tools_line.to_string()),
    ];
    assert_eq!(recorded, expected_posts);

    let expected_stdout = concat!(
        r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26"}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[]}}"#,
        "\n",
    );
    assert_eq!(raw, expected_stdout);
}

#[tokio::test]
async fn session_recovery_rejects_initialize_answer_with_different_id() {
    for sse in [false, true] {
        let posts: RecordedPosts = Arc::default();
        let deleted_sid: Arc<Mutex<Option<String>>> = Arc::default();
        let initializes = Arc::new(AtomicUsize::new(0));
        let stub = Router::new().route(
            "/api/mcp-proxy/example-memory",
            any({
                let posts = Arc::clone(&posts);
                let deleted_sid = Arc::clone(&deleted_sid);
                let initializes = Arc::clone(&initializes);
                move |method: gotcha::axum::http::Method, headers: HeaderMap, body: Bytes| {
                    let posts = Arc::clone(&posts);
                    let deleted_sid = Arc::clone(&deleted_sid);
                    let initializes = Arc::clone(&initializes);
                    async move {
                        let sid = headers.get("mcp-session-id").and_then(|v| v.to_str().ok()).map(str::to_string);
                        if method == gotcha::axum::http::Method::DELETE {
                            *deleted_sid.lock().unwrap() = sid;
                            return Response::builder().status(StatusCode::NO_CONTENT).body(Body::empty()).unwrap();
                        }
                        let raw_body = String::from_utf8(body.to_vec()).expect("utf-8 body");
                        posts.lock().unwrap().push((sid.clone(), raw_body));
                        let req: Value = serde_json::from_slice(&body).expect("json body");
                        match req["method"].as_str().unwrap_or("") {
                            "initialize" => {
                                let n = initializes.fetch_add(1, Ordering::SeqCst) + 1;
                                if n == 1 {
                                    Response::builder()
                                        .status(StatusCode::OK)
                                        .header("content-type", "application/json")
                                        .header("mcp-session-id", "sid-1")
                                        .body(Body::from(r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26"}}"#))
                                        .unwrap()
                                } else if sse {
                                    Response::builder()
                                        .status(StatusCode::OK)
                                        .header("content-type", "text/event-stream")
                                        .header("mcp-session-id", "sid-2")
                                        .body(Body::from(
                                            "data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":\"2025-03-26\"}}\n\n",
                                        ))
                                        .unwrap()
                                } else {
                                    Response::builder()
                                        .status(StatusCode::OK)
                                        .header("content-type", "application/json")
                                        .header("mcp-session-id", "sid-2")
                                        .body(Body::from(
                                            r#"{"jsonrpc":"2.0","id":"wrong-id","result":{"protocolVersion":"2025-03-26"}}"#,
                                        ))
                                        .unwrap()
                                }
                            }
                            _ => Response::builder().status(StatusCode::NOT_FOUND).body(Body::empty()).unwrap(),
                        }
                    }
                }
            }),
        );
        let addr = spawn(stub).await;

        let init_line = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#;
        let tools_line = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#;
        let (result, raw) = run_raw(vec![line(init_line), line(tools_line)], config_for(addr, "rhm1.wire-test-token"), 1).await;
        result.expect("bridge ok");

        let expected_stdout = concat!(
            r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26"}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":2,"error":{"code":-32002,"message":"MCP server \"example-memory\" session expired and starting it again failed (initialize was not answered); next attempt in 500 ms"}}"#,
            "\n",
        );
        assert_eq!(raw, expected_stdout, "sse={sse}");

        // Only initialize, expired tools/list, and the failed re-initialize were sent:
        // no notifications/initialized and no retry.
        assert_eq!(posts.lock().unwrap().len(), 3, "sse={sse}");
        assert_eq!(deleted_sid.lock().unwrap().as_deref(), Some("sid-1"), "sse={sse}");
    }
}
