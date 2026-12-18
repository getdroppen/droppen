//! A cross-session send whose caller goes away before the target takes the
//! message, as an MCP client that gives up on a target still reopening its
//! session does: the delivery goes on, and is counted and audited as it ends,
//! as if the caller had waited.

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_send_whose_caller_goes_away_is_settled_once_the_target_takes_it() {
    let (dir, state, cfg) = build_harness();
    add_session(dir.path(), &cfg, "sender", SessionScope::Owned, "/repo");
    add_session(dir.path(), &cfg, "target", SessionScope::Owned, "/repo");
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    cfg.lock()
        .unwrap()
        .send_gates
        .insert((Source::Claude, "target".to_string()), (entered_tx, release_rx));

    let handler = tokio::spawn(send_agent_message(
        State(state.clone()),
        caller_of("sender"),
        ApiJson(SendAgentMessageBody {
            target: "claude/target".to_string(),
            message: "while you were away".to_string(),
            delivery: SendDeliveryMode::Queue,
            queue_position: None,
            reason: None,
        }),
    ));
    tokio::time::timeout(Duration::from_secs(5), entered_rx)
        .await
        .expect("the send reached the provider")
        .expect("entered");
    // The caller's connection drops, and the handler's future with it.
    handler.abort();
    let _ = handler.await;
    let _ = release_tx.send(());

    let deadline = Instant::now() + Duration::from_secs(5);
    while store::list_audit(&state.paths, Some("claude/target"), 5).is_empty() {
        assert!(Instant::now() < deadline, "the delivery was never audited");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let audit = store::list_audit(&state.paths, Some("claude/target"), 5);
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].action, "send_message");
    assert_eq!(audit[0].content_sha256, sha256_hex(b"while you were away"));
    assert_eq!(state.drive.agents.hop_for("claude/target"), Some(1), "its hop is kept");
    let delivered = cfg.lock().unwrap().delivered_texts.clone();
    assert!(
        delivered.iter().any(|(id, text)| id == "target" && text.contains("while you were away")),
        "{delivered:?}"
    );
}
