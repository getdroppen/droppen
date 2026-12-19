//! The sends kept under a key, on a clock the tests move: one under way is
//! never forgotten, however long it takes; an answer is kept for its time
//! from when it came, and never less; a refusal is never kept, so the sends
//! waiting on each are told each; and past the most kept, under way or
//! answered, a send under a new key is refused.

use std::sync::atomic::{AtomicUsize, Ordering};

use super::super::types::SendDeliveryStatus;
use super::*;

/// The answer of a send delivered as `qid`.
fn delivered(qid: &str) -> SendAgentMessageResponse {
    SendAgentMessageResponse {
        accepted: true,
        queued: false,
        delivery_status: SendDeliveryStatus::Delivered,
        qid: qid.to_string(),
        queue_position: None,
        queue_end: None,
        interrupted: false,
        steer_note: None,
        target: "claude/target".to_string(),
        hop: 1,
        duplicate: None,
    }
}

/// A send of `what` under `key`, on a task of its own: counted in `made` as
/// it starts, it is delivered as `qid` once `go` says `true`, and refused
/// when it says `false`.
fn sending(sends: &Arc<KeyedSends>, made: &Arc<AtomicUsize>, key: &str, qid: &str, go: oneshot::Receiver<bool>) -> tokio::task::JoinHandle<Answer> {
    let (sends, made, key, qid) = (sends.clone(), made.clone(), key.to_string(), qid.to_string());
    tokio::spawn(async move {
        let deliver = async move {
            made.fetch_add(1, Ordering::SeqCst);
            if go.await.unwrap_or(false) {
                Ok(delivered(&qid))
            } else {
                Err(ApiError::conflict("refused"))
            }
        };
        sends.send(key, "what".to_string(), deliver).await
    })
}

/// Run the other tasks until `what` holds.
async fn until(what: &str, mut condition: impl FnMut() -> bool) {
    for _ in 0..10_000 {
        if condition() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("never came: {what}");
}

/// A send made at once, and delivered as `qid`.
async fn made_now(sends: &Arc<KeyedSends>, made: &Arc<AtomicUsize>, key: &str, qid: &str) {
    let (go, wait) = oneshot::channel();
    let send = sending(sends, made, key, qid, wait);
    let _ = go.send(true);
    send.await.expect("joined").expect("delivered");
}

/// Whether a send under `key` is kept, as a send made again would find it.
fn kept_under(sends: &KeyedSends, key: &str) -> bool {
    sends.replay(key, "what").is_some()
}

/// An answer outlives the longest a send takes and its caller waits.
#[test]
fn an_answer_is_kept_past_the_longest_send() {
    assert!(KEEP_FOR > 2 * droppen_provider::AGENT_OPEN_BUDGET, "{KEEP_FOR:?}");
}

/// A send still under way long after it was made is still the one a send
/// made again under its key waits for: delivered once.
#[tokio::test(start_paused = true)]
async fn a_send_under_way_is_kept_however_long_it_takes() {
    let (sends, made) = (Arc::new(KeyedSends::default()), Arc::new(AtomicUsize::new(0)));
    let (go, wait) = oneshot::channel();
    let first = sending(&sends, &made, "caller:job", "q-1", wait);
    until("the first to start", || made.load(Ordering::SeqCst) == 1).await;

    tokio::time::advance(3 * KEEP_FOR).await;
    let (_never, unused) = oneshot::channel();
    let again = sending(&sends, &made, "caller:job", "q-2", unused);
    until("the send made again to wait", || sends.joined() == 1).await;
    let _ = go.send(true);

    let first = first.await.expect("joined").expect("delivered");
    let again = again.await.expect("joined").expect("the first's answer");
    assert_eq!((first.qid.as_str(), first.duplicate), ("q-1", None));
    assert_eq!((again.qid.as_str(), again.duplicate), ("q-1", Some(true)));
    assert_eq!(made.load(Ordering::SeqCst), 1, "delivered once");
}

/// An answer is kept for its time from when it came, not from when the send
/// was made.
#[tokio::test(start_paused = true)]
async fn an_answer_is_kept_for_its_time_from_when_it_came() {
    let (sends, made) = (Arc::new(KeyedSends::default()), Arc::new(AtomicUsize::new(0)));
    let (go, wait) = oneshot::channel();
    let first = sending(&sends, &made, "caller:job", "q-1", wait);
    until("the first to start", || made.load(Ordering::SeqCst) == 1).await;
    tokio::time::advance(2 * KEEP_FOR).await;
    let _ = go.send(true);
    first.await.expect("joined").expect("delivered");

    tokio::time::advance(KEEP_FOR - Duration::from_secs(1)).await;
    let replayed = sends.replay("caller:job", "what").expect("kept").await.expect("its answer");
    assert_eq!((replayed.qid.as_str(), replayed.duplicate), ("q-1", Some(true)));
    tokio::time::advance(Duration::from_secs(2)).await;
    assert!(!kept_under(&sends, "caller:job"), "forgotten once its time is up");
}

/// Each refused send is forgotten before those waiting on it are told, one
/// refusal after another: every one of them is told its own send's
/// refusal, and the send after them is a fresh one.
#[tokio::test(start_paused = true)]
async fn the_sends_waiting_on_each_refused_send_are_told_its_refusal() {
    let (sends, made) = (Arc::new(KeyedSends::default()), Arc::new(AtomicUsize::new(0)));
    for round in 1..=2 {
        let (go, wait) = oneshot::channel();
        let first = sending(&sends, &made, "caller:job", "q", wait);
        until("the send to start", || made.load(Ordering::SeqCst) == round).await;
        let (_never, unused) = oneshot::channel();
        let follower = sending(&sends, &made, "caller:job", "q", unused);
        until("its follower to wait", || sends.joined() == round).await;
        let _ = go.send(false);

        let refused = first.await.expect("joined").expect_err("refused");
        let told = follower.await.expect("joined").expect_err("told the refusal");
        assert_eq!((told.status(), told.body()), (refused.status(), refused.body()));
        assert!(!kept_under(&sends, "caller:job"), "a refusal is not kept");
    }
    made_now(&sends, &made, "caller:job", "q-3").await;
    assert_eq!(made.load(Ordering::SeqCst), 3, "each refusal's follower made nothing");
}

/// Past the most kept, a send under a new key is refused, and no answer is
/// forgotten for it: a send made again under a kept key within its time is
/// answered as the first, which made nothing more. Once the answers' time is
/// up there is room again.
#[tokio::test(start_paused = true)]
async fn past_the_most_kept_a_send_under_a_new_key_is_refused() {
    let (sends, made) = (Arc::new(KeyedSends::bounded(2)), Arc::new(AtomicUsize::new(0)));
    made_now(&sends, &made, "caller:k", "q-k").await;
    made_now(&sends, &made, "caller:b", "q-b").await;
    let (_never, unused) = oneshot::channel();
    let refused = sending(&sends, &made, "caller:c", "q-c", unused)
        .await
        .expect("joined")
        .expect_err("no room");
    assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);

    tokio::time::advance(KEEP_FOR - Duration::from_secs(1)).await;
    let (_never, unused) = oneshot::channel();
    let again = sending(&sends, &made, "caller:k", "q-k2", unused)
        .await
        .expect("joined")
        .expect("the first's answer");
    assert_eq!((again.qid.as_str(), again.duplicate), ("q-k", Some(true)));
    assert_eq!(made.load(Ordering::SeqCst), 2, "k made once, c not at all");

    tokio::time::advance(Duration::from_secs(2)).await;
    made_now(&sends, &made, "caller:c", "q-c").await;
    assert_eq!(made.load(Ordering::SeqCst), 3);
}

/// A send under way holds its place among those kept: a send under a new
/// key is refused while it runs, and while its answer is kept; one made
/// again under its key waits for it.
#[tokio::test(start_paused = true)]
async fn a_send_under_way_holds_its_place() {
    let (sends, made) = (Arc::new(KeyedSends::bounded(1)), Arc::new(AtomicUsize::new(0)));
    let (go, wait) = oneshot::channel();
    let first = sending(&sends, &made, "caller:a", "q-a", wait);
    until("the first to start", || made.load(Ordering::SeqCst) == 1).await;

    let (_never, unused) = oneshot::channel();
    let refused = sending(&sends, &made, "caller:b", "q-b", unused)
        .await
        .expect("joined")
        .expect_err("no room");
    assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
    let (_never, unused) = oneshot::channel();
    let again = sending(&sends, &made, "caller:a", "q-a2", unused);
    until("the send made again to wait", || sends.joined() == 1).await;
    let _ = go.send(true);
    first.await.expect("joined").expect("delivered");
    assert_eq!(again.await.expect("joined").expect("the first's answer").qid, "q-a");

    let (_never, unused) = oneshot::channel();
    let still = sending(&sends, &made, "caller:b", "q-b", unused)
        .await
        .expect("joined")
        .expect_err("its answer is kept");
    assert_eq!(still.status(), StatusCode::TOO_MANY_REQUESTS);
    tokio::time::advance(KEEP_FOR).await;
    made_now(&sends, &made, "caller:b", "q-b").await;
    assert_eq!(made.load(Ordering::SeqCst), 2, "the refused sends made nothing");
}

/// What a send is of is kept as a digest of a fixed size, however long its
/// message, and tells another target or message from it.
#[test]
fn what_a_send_is_of_is_kept_as_a_digest() {
    let message = "x".repeat(16 * 1024);
    let kept = fingerprint("claude/target", &message);
    assert_eq!(kept.len(), 64, "{kept}");
    assert!(!kept.contains("xxxx"));
    assert_ne!(kept, fingerprint("claude/other", &message));
    assert_ne!(kept, fingerprint("claude/target", "y"));
    assert_ne!(fingerprint("a", "b\nc"), fingerprint("a\nb", "c"), "where the target ends is part of it");
}
