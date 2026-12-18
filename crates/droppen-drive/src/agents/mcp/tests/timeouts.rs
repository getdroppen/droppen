//! How long each tool waits for the server. A send or a start may have to
//! start the target's agent and open its session first, which takes up to
//! [`droppen_provider::AGENT_OPEN_BUDGET`]: those two wait longer than that.
//! Every other tool is answered at once, and keeps the client's own wait. A
//! call whose answer came cut short fails, its outcome unknown.

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;

/// A server that answers every call `after` it came, as one whose target
/// agent takes that long to open its session; and its address.
async fn answering_after(after: Duration) -> (String, tokio::task::JoinHandle<()>) {
    let app = Router::new().fallback(move || async move {
        tokio::time::sleep(after).await;
        Json(json!({ "ok": true }))
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        let _ = gotcha::axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), server)
}

/// Every tool, with arguments it takes.
fn every_tool() -> Vec<(&'static str, Value)> {
    vec![
        ("list_agents", Value::Null),
        ("send_message", json!({"target": "worker-a", "message": "go on"})),
        ("cancel_queued_message", json!({"target": "worker-a", "qid": "q-1", "reason": "obsolete"})),
        ("read_session", json!({"target": "worker-a"})),
        ("start_session", json!({"cwd": "/repo", "initialPrompt": "do work"})),
        ("archive_session", json!({"target": "worker-a", "reason": "done"})),
        ("unarchive_session", json!({"target": "worker-a", "reason": "again"})),
        ("list_pending", Value::Null),
        (
            "answer_permission",
            json!({"target": "worker-a", "requestId": "p1", "decision": "allow", "reason": "safe"}),
        ),
        (
            "answer_question",
            json!({"target": "worker-a", "requestId": "q1", "response": "A", "reason": "asked"}),
        ),
        ("list_accounts", Value::Null),
        ("subscribe_status", json!({"target": "worker-a", "events": ["exit"]})),
        ("set_status_receipts", json!({"enabled": false})),
    ]
}

/// A server slower than the client's own wait — here scaled down from the
/// 30 s every other call keeps, as a session reloaded for longer than that
/// is: a send and a start still get their answer, and every other tool gives
/// up at the client's wait, saying so.
#[tokio::test]
async fn a_send_and_a_start_outwait_the_wait_every_other_tool_keeps() {
    let (base_url, server) = answering_after(Duration::from_millis(800)).await;
    let client = droppen_base::outbound::plain_client(Some(Duration::from_millis(200))).expect("a client");
    let tools = every_tool();
    assert_eq!(tools.len(), tool_definitions().len(), "every tool is here");
    for (tool, args) in tools {
        let result = call_tool(&client, &base_url, "rha1.test-token", tool, args).await;
        let text = &result.content[0].text;
        if matches!(tool, "send_message" | "start_session") {
            assert!(!result.is_error, "{tool}: {text}");
        } else {
            assert!(
                result.is_error && text.starts_with("Droppen server did not answer in time: "),
                "{tool}: {text}"
            );
        }
    }
    server.abort();
}

/// What the longer wait is made of: the longest a provider takes to open a
/// session for a message, and the wait every other call keeps on top for
/// what the server does around that. Only a send and a start get it.
#[test]
fn a_send_and_a_start_outwait_the_longest_opening_of_a_session() {
    assert_eq!(HTTP_TIMEOUT, Duration::from_secs(30));
    assert!(SPAWN_HTTP_TIMEOUT > droppen_provider::AGENT_OPEN_BUDGET, "{SPAWN_HTTP_TIMEOUT:?}");
    assert_eq!(SPAWN_HTTP_TIMEOUT - droppen_provider::AGENT_OPEN_BUDGET, HTTP_TIMEOUT);
    assert_eq!(longer_wait(AGENTS_SEND_PATH), Some(SPAWN_HTTP_TIMEOUT));
    assert_eq!(longer_wait(AGENTS_SESSIONS_PATH), Some(SPAWN_HTTP_TIMEOUT));
    for path in [
        AGENTS_LIST_PATH,
        AGENTS_QUEUE_CANCEL_PATH,
        AGENTS_SESSIONS_ARCHIVE_PATH,
        AGENTS_PERMISSIONS_ANSWER_PATH,
    ] {
        assert_eq!(longer_wait(path), None, "{path}");
    }
}

/// Read one whole HTTP request off `stream`: its head, then as much body as
/// the head says.
async fn read_request(stream: &mut tokio::net::TcpStream) -> Vec<u8> {
    let mut request = Vec::new();
    let mut buf = [0_u8; 4096];
    let head_end = loop {
        if let Some(at) = request.windows(4).position(|window| window == b"\r\n\r\n") {
            break at + 4;
        }
        let n = stream.read(&mut buf).await.expect("the request's head");
        assert!(n > 0, "the request ended before its head did");
        request.extend_from_slice(&buf[..n]);
    };
    let head = String::from_utf8_lossy(&request[..head_end]).to_ascii_lowercase();
    let length: usize = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .map_or(0, |value| value.trim().parse().expect("a length"));
    while request.len() < head_end + length {
        let n = stream.read(&mut buf).await.expect("the request's body");
        assert!(n > 0, "the request ended before its body did");
        request.extend_from_slice(&buf[..n]);
    }
    request
}

/// A server that reads the whole request, answers it with a `200` that has
/// less of its body than it says, and closes its side. The send is not taken
/// for one that went: it fails, its outcome unknown.
#[tokio::test]
async fn a_send_whose_answer_is_cut_short_is_no_answer() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let base_url = format!("http://{}", listener.local_addr().expect("addr"));
    let cutting_short = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let request = read_request(&mut stream).await;
            let request = String::from_utf8_lossy(&request);
            assert!(request.contains("\"go on\""), "the send's whole body: {request}");
            let head = b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 64\r\n\r\n{\"accepted\":";
            stream.write_all(head).await.expect("the answer's start");
            stream.shutdown().await.expect("its side closed");
        }
    });
    let client = http_client().expect("the client");
    let args = json!({"target": "worker-a", "message": "go on"});
    let result = call_tool(&client, &base_url, "rha1.test-token", "send_message", args).await;
    cutting_short.abort();
    let text = &result.content[0].text;
    assert!(result.is_error, "not taken for an answer: {text}");
    assert!(text.starts_with("Droppen server's answer was cut short: "), "{text}");
}
