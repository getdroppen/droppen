//! Calls on one connection are answered as they are done: a send waiting for
//! its target's agent to open the session holds up no `ping`, no read and no
//! answer to a permission behind it, and is answered in its turn, even once
//! its input has ended.

use std::sync::Arc;

use futures_util::FutureExt;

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

/// What a tool's answer carries: its text, read as the JSON it is.
fn payload(answer: &Value) -> Value {
    let text = answer["result"]["content"][0]["text"].as_str().unwrap_or_default();
    serde_json::from_str(text).unwrap_or_else(|_| panic!("a JSON payload: {answer}"))
}

/// The server is polled here, not on a task of its own, so that what it has
/// read when the send's answer is let go is known: the end of its input, the
/// send still under way.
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
    let client = http_client().expect("the client");
    let creds = Credentials::Inline {
        base_url,
        token: "rha1.test-token".to_string(),
    };
    let mut serving = std::pin::pin!(serve_lines(rx, Answers(written, Vec::new()), &client, &creds));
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

    let mut first = HashMap::new();
    while first.len() < 4 {
        let answer = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::select! {
                served = &mut serving => panic!("served everything with the send still waiting: {served:?}"),
                answer = answers.recv() => answer.expect("an answer"),
            }
        })
        .await
        .expect("answered while the send waits");
        assert!(answer.get("error").is_none(), "{answer}");
        assert_ne!(answer["result"]["isError"], true, "{answer}");
        let id = answer["id"].as_i64().expect("an id");
        assert!(first.insert(id, answer).is_none(), "one answer to call {id}");
    }
    assert_eq!(first[&2]["result"], json!({}), "ping");
    assert_eq!(payload(&first[&3]), json!({ "messages": [] }), "read_session");
    assert_eq!(payload(&first[&4]), json!({ "permissions": [] }), "list_pending");
    assert_eq!(payload(&first[&5]), json!({ "delivered": true }), "answer_permission");
    assert!(answers.try_recv().is_err(), "the send is still waiting");

    // The input ends while the send still waits. Polled once more, the
    // server reads that end, the send's answer not yet let go: what it does
    // from there is answer what still runs, and nothing else.
    drop(lines);
    assert!(serving.as_mut().now_or_never().is_none(), "it still has the send to answer");
    assert!(answers.try_recv().is_err(), "nothing is answered at the end of the input");
    opened.notify_one();
    tokio::time::timeout(Duration::from_secs(10), serving)
        .await
        .expect("ends once the send is answered")
        .expect("served");
    let sent = answers.try_recv().expect("the send is answered once its target opens");
    assert!(sent.get("error").is_none(), "{sent}");
    assert_eq!(sent["id"], 1);
    assert_eq!(sent["result"]["isError"], false, "{sent}");
    assert_eq!(payload(&sent), json!({ "accepted": true, "qid": "q-1" }), "send_message");
    assert!(answers.try_recv().is_err(), "one answer a call");
    server.abort();
}
