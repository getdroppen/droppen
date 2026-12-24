//! Byte-exact wire checks for the three outbound JSON-RPC 2.0 messages sent by
//! [`check_server`] over both Streamable HTTP and `stdio`.

use gotcha::axum::body::Bytes;

use super::*;

fn expected_requests() -> [String; 3] {
    [
        format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2025-03-26","capabilities":{{}},"clientInfo":{{"name":"droppen","version":"{}"}}}}}}"#,
            droppen_http::SERVER_VERSION,
        ),
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#.to_string(),
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#.to_string(),
    ]
}

#[tokio::test]
async fn http_check_sends_exact_jsonrpc_request_bytes_and_headers() {
    let seen_bodies = Arc::new(Mutex::new(Vec::<Bytes>::new()));
    let seen_headers = Arc::new(Mutex::new(Vec::<(Option<String>, Option<String>)>::new()));
    let bodies_clone = Arc::clone(&seen_bodies);
    let headers_clone = Arc::clone(&seen_headers);

    let app = Router::new().route(
        "/mcp",
        post(move |headers: HeaderMap, body: Bytes| {
            let bodies_clone = Arc::clone(&bodies_clone);
            let headers_clone = Arc::clone(&headers_clone);
            async move {
                let content_type = headers
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                let accept = headers.get("accept").and_then(|v| v.to_str().ok()).map(str::to_string);
                headers_clone.lock().expect("headers lock").push((content_type, accept));

                let index = {
                    let mut bodies = bodies_clone.lock().expect("bodies lock");
                    let index = bodies.len();
                    bodies.push(body);
                    index
                };

                match index {
                    0 => (
                        StatusCode::OK,
                        [("content-type", "application/json")],
                        r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26","serverInfo":{"name":"example-http","version":"1.0.0"},"capabilities":{"tools":{}}}}"#,
                    )
                        .into_response(),
                    1 => StatusCode::ACCEPTED.into_response(),
                    2 => (
                        StatusCode::OK,
                        [("content-type", "application/json")],
                        r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"ping"}]}}"#,
                    )
                        .into_response(),
                    _ => StatusCode::BAD_REQUEST.into_response(),
                }
            }
        }),
    );

    let (url, task) = spawn_router(app).await;
    let server = http_server(url, vec![]);
    let client = no_redirect_test_client();
    let result = check_server(&client, &server, &std::env::temp_dir(), |t| t.to_string()).await;
    task.abort();

    assert_eq!(result.state, McpServerCheckState::Ready, "{result:?}");

    let headers = seen_headers.lock().expect("headers lock").clone();
    assert_eq!(
        headers,
        vec![
            (
                Some("application/json".to_string()),
                Some("application/json, text/event-stream".to_string()),
            );
            3
        ]
    );

    let bodies: Vec<String> = seen_bodies
        .lock()
        .expect("bodies lock")
        .iter()
        .map(|b| String::from_utf8(b.to_vec()).expect("utf-8 request body"))
        .collect();
    assert_eq!(bodies, expected_requests());
}

#[cfg(unix)]
#[tokio::test]
async fn stdio_check_sends_exact_jsonrpc_request_lines() {
    let dir = tempfile::tempdir().expect("tempdir");
    let capture = dir.path().join("requests.ndjson");
    let script = format!(
        r#"#!/bin/sh
out="{}"
count=0
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$out"
  count=$((count + 1))
  case "$count" in
    1)
      printf '%s\n' '{{"jsonrpc":"2.0","id":1,"result":{{"protocolVersion":"2025-03-26","serverInfo":{{"name":"example-stdio","version":"0.1.0"}},"capabilities":{{"tools":{{}}}}}}}}'
      ;;
    3)
      printf '%s\n' '{{"jsonrpc":"2.0","id":2,"result":{{"tools":[{{"name":"ping"}}]}}}}'
      exit 0
      ;;
  esac
done
"#,
        capture.display(),
    );

    let server = stdio_server(dir.path(), "capture-mcp.sh", &script, "example-cap-aaaaaaaa", 5);
    let result = check_server(&local_client(), &server, &std::env::temp_dir(), |t| t.to_string()).await;
    assert_eq!(result.state, McpServerCheckState::Ready, "{result:?}");

    let expected: String = expected_requests().into_iter().map(|line| format!("{line}\n")).collect();
    let actual = std::fs::read(&capture).expect("captured stdio requests");
    assert_eq!(String::from_utf8(actual).expect("utf-8 captured stdio requests"), expected);
}
