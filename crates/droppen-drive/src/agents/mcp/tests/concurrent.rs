//! Calls on one connection are answered as they are done: a send waiting for
//! its target's agent to open the session holds up no `ping`, no read and no
//! answer to a permission behind it, and is answered in its turn, even once
//! its input has ended.

use std::sync::Arc;

use super::*;

/// The answers written to it, a line each, to read as they come.
struct Answers(mpsc::UnboundedSender<Value>, Vec<u8>);

impl Write for Answers {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.1.extend_from_slice(buf);
        while let Some(end) = self.1.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = self.1.drain(..=end).collect();
            let _ = self.0.send(serde_json::from_slice(&line).expect("a JSON line"));
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_send_waiting_for_its_target_holds_up_no_call_behind_it() {
    let opened = Arc::new(tokio::sync::Notify::new());
    let app = Router::new()
        .route(
            AGENTS_SEND_PATH,
            post({
                let opened = opened.clone();
                move || async move {
                    // The target's agent opens its session once the test says so.
                    opened.notified().await;
                    Json(json!({ "accepted": true, "qid": "q-1" }))
                }
            }),
        )
        .route(AGENTS_TRANSCRIPT_QUERY_PATH, get(|| async { Json(json!({ "messages": [] })) }))
        .route(AGENTS_PENDING_PATH, get(|| async { Json(json!({ "permissions": [] })) }))
        .route(AGENTS_PERMISSIONS_ANSWER_PATH, post(|| async { Json(json!({ "delivered": true })) }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let base_url = format!("http://{}", listener.local_addr().expect("addr"));
    let server = tokio::spawn(async move {
        let _ = gotcha::axum::serve(listener, app).await;
    });

    let (lines, rx) = mpsc::channel(32);
    let (written, mut answers) = mpsc::unbounded_channel();
    let serving = tokio::spawn(async move {
        let client = http_client().expect("the client");
        let creds = Credentials::Inline {
            base_url,
            token: "rha1.test-token".to_string(),
        };
        serve_lines(rx, Answers(written, Vec::new()), &client, &creds).await
    });
    let calls = [
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"send_message","arguments":{"target":"worker-a","message":"go on"}}}),
        json!({"jsonrpc":"2.0","id":2,"method":"ping","params":{}}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"read_session","arguments":{"target":"worker-a"}}}),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"list_pending","arguments":{}}}),
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"answer_permission","arguments":{"target":"worker-a","requestId":"p1","decision":"allow","reason":"safe"}}}),
    ];
    for call in &calls {
        lines.send(Ok(StdinLine::Line(call.to_string()))).await.expect("a line");
    }

    let mut first = Vec::new();
    for _ in 0..4 {
        let answer = tokio::time::timeout(Duration::from_secs(10), answers.recv())
            .await
            .expect("answered while the send waits")
            .expect("an answer");
        assert!(answer.get("error").is_none(), "{answer}");
        assert_ne!(answer["result"]["isError"], true, "{answer}");
        first.push(answer["id"].as_i64().expect("an id"));
    }
    first.sort_unstable();
    assert_eq!(first, [2, 3, 4, 5], "everything behind the send, and not the send");
    assert!(answers.try_recv().is_err(), "the send is still waiting");

    // The input ends while the send still waits: the server answers it, and
    // ends once it has.
    drop(lines);
    assert!(!serving.is_finished(), "it still has the send to answer");
    opened.notify_one();
    let sent = tokio::time::timeout(Duration::from_secs(10), answers.recv())
        .await
        .expect("the send is answered once its target opens")
        .expect("an answer");
    assert!(sent.get("error").is_none(), "{sent}");
    assert_eq!(sent["id"], 1);
    assert_eq!(sent["result"]["isError"], false, "{sent}");
    assert!(
        sent["result"]["content"][0]["text"].as_str().unwrap_or_default().contains("q-1"),
        "{sent}"
    );

    tokio::time::timeout(Duration::from_secs(10), serving)
        .await
        .expect("ends with its input")
        .expect("joined")
        .expect("served");
    server.abort();
}
