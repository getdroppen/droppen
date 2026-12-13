//! What a process says with no request open to take it: dropped, and
//! nothing to do. Told without the reaper's timing: the idle clock is read
//! where the reaper reads it, around one message handed to the host.

use super::*;

fn note() -> String {
    json!({"jsonrpc": "2.0", "method": "notifications/message", "params": {"data": "to nobody"}}).to_string()
}

/// A message no request takes leaves its process's idle clock where it
/// was, and the process running and answering; the same message with a
/// request open goes to it, and is something to do.
#[tokio::test]
async fn a_message_no_request_takes_is_dropped_and_is_nothing_to_do() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (hosts, leases) = hosts_with(dir.path(), STDIO_IDLE, &["sess-1"]);
    let one = start(&hosts, &server(dir.path(), "example-local"), "acp/sess-1", leases[0].nonce()).await;
    let earlier = Instant::now().checked_sub(Duration::from_secs(1)).expect("a second ago");

    lock(&one.state).last_used = earlier;
    one.deliver(note()).await;
    assert_eq!(lock(&one.state).last_used, earlier, "nothing to do");
    assert_eq!(lock(&one.state).unheard, 1, "dropped");
    assert!(!one.is_stopping(), "it goes on");
    assert_eq!(said(&one, 1, "echo").await, format!("token {TOKEN}"), "it goes on");

    let mut open = one.exchange(&request(2, "tools/call", json!({"name": "silent"}))).await.expect("sent");
    lock(&one.state).last_used = earlier;
    one.deliver(note()).await;
    assert!(lock(&one.state).last_used > earlier, "something to do");
    let got = tokio::time::timeout(Duration::from_secs(10), open.recv())
        .await
        .expect("in time")
        .expect("a message");
    assert!(got.text.contains("to nobody"), "{}", got.text);
    assert_eq!(lock(&one.state).unheard, 1);
    drop(open);
    hosts.stop(one.sid(), "test").await;
}
