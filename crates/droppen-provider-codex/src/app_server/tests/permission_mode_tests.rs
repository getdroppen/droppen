//! The permission mode an app server runs a session in, as the row reports
//! it ([`protocol::permission_mode`], [`State::permission`]).

use super::*;

/// Every shape Codex writes a policy in, read back with every id that maps
/// to it, an id that does not, and none: the policy decides, and the id only
/// names it.
#[test]
fn every_sandbox_policy_reads_back_as_the_picker_id_it_runs() {
    let shapes = |kind: &str, thread: &str| [json!({ "type": kind }), json!({ "type": kind, "networkAccess": false }), json!(thread)];
    for policy in shapes("workspaceWrite", "workspace-write") {
        for named in [None, Some("auto"), Some("workspace-write"), Some("read-only"), Some("bypass-all")] {
            assert_eq!(
                protocol::permission_mode(&policy, named).as_deref(),
                Some("auto"),
                "{policy} named {named:?}"
            );
        }
    }
    for policy in shapes("readOnly", "read-only") {
        for named in [None, Some("read-only"), Some("auto"), Some("full-access")] {
            assert_eq!(
                protocol::permission_mode(&policy, named).as_deref(),
                Some("read-only"),
                "{policy} named {named:?}"
            );
        }
    }
    for policy in shapes("dangerFullAccess", "danger-full-access") {
        for (named, reads) in [
            (Some("full-access"), Some("full-access")),
            (Some("danger-full-access"), Some("full-access")),
            (Some("bypass-all"), Some("bypass-all")),
            // Either guess would tell a client that picked the other one its
            // pick is still waiting: no answer rather than a wrong one.
            (None, None),
            (Some("auto"), None),
        ] {
            assert_eq!(protocol::permission_mode(&policy, named).as_deref(), reads, "{policy} named {named:?}");
        }
    }
    for unknown in [Value::Null, json!({}), json!({ "type": "externalSandbox" }), json!("something-new")] {
        assert_eq!(protocol::permission_mode(&unknown, Some("auto")), None, "{unknown}");
    }
}

/// A turn started under `permission`, as the next one the harness's driver
/// runs: sent, started, acknowledged.
async fn turn_under(h: &mut Harness, permission: &str, turn: &str) {
    let options = SendOptions {
        permission: Some(permission.to_owned()),
        ..Default::default()
    };
    h.enqueue_with(permission, &options).await;
    h.driver.submit(0, false).await.unwrap();
    let start = h.request().await;
    h.event(json!({"method":"turn/started","params":{"threadId":"test-thread","turn":{"id":turn,"status":"inProgress"}}}))
        .await;
    h.event(json!({"id":start["id"],"result":{"turn":{"id":turn,"status":"inProgress"}}}))
        .await;
}

async fn turn_ends(h: &mut Harness, turn: &str) {
    h.event(json!({"method":"turn/completed","params":{"threadId":"test-thread","turn":{"id":turn,"status":"completed"}}}))
        .await;
}

/// `full-access` and `bypass-all` run one policy, so a session that picks
/// the other one is running its pick already, and is never shown a change
/// waiting to apply for it. A pick of another policy is still the next
/// turn's to bring.
#[tokio::test]
async fn full_access_and_bypass_all_never_read_as_a_change_waiting_to_apply() {
    let mut h = Harness::new().await;
    let (handle, _commands) = h.handle();
    turn_under(&mut h, "full-access", "turn-1").await;
    assert_eq!(handle.state().permission_mode.as_deref(), Some("full-access"));

    h.driver.command(Cmd::PermissionPicked("bypass-all".into())).await.unwrap();
    assert_eq!(handle.state().permission_mode.as_deref(), Some("bypass-all"), "the pick is what runs");
    turn_ends(&mut h, "turn-1").await;

    // A message sent before the pick, or by an agent, still says
    // `full-access`: the same policy, so the name the session picked stays.
    turn_under(&mut h, "full-access", "turn-2").await;
    assert_eq!(handle.state().permission_mode.as_deref(), Some("bypass-all"));

    h.driver.command(Cmd::PermissionPicked("auto".into())).await.unwrap();
    assert_eq!(
        handle.state().permission_mode.as_deref(),
        Some("bypass-all"),
        "another policy is not running until a turn brings it"
    );
    turn_ends(&mut h, "turn-2").await;
    turn_under(&mut h, "auto", "turn-3").await;
    assert_eq!(handle.state().permission_mode.as_deref(), Some("auto"));
    assert_eq!(handle.state().requested_permission_mode, None, "codex does not set requestedPermissionMode");
    assert_eq!(handle.state().scheduled, None, "codex schedules nothing this server sees");
}

/// The name survives a restart with the state it describes: it is in the
/// journal row, and a row from before it read back unchanged.
#[test]
fn the_permission_name_is_kept_in_the_journal_and_optional_in_it() {
    let named = State {
        permission: Some("bypass-all".into()),
        ..State::default()
    };
    let row = serde_json::to_value(&named).unwrap();
    assert_eq!(row["permission"], "bypass-all");
    let back: State = serde_json::from_value(row).unwrap();
    assert_eq!(back.permission.as_deref(), Some("bypass-all"));
    let unnamed = serde_json::to_value(State::default()).unwrap();
    assert!(unnamed.get("permission").is_none(), "a row with no name stays the bytes it was");
}

/// The default answer of the trait: Codex takes every setting with the next
/// turn, so there is nothing to apply and its process is left alone.
#[tokio::test]
async fn applying_settings_to_a_codex_session_is_not_needed_and_touches_nothing() {
    let mut h = Harness::new().await;
    turn_under(&mut h, "auto", "turn-1").await;
    let providers = h.providers.clone();
    assert_eq!(
        providers.apply_settings(Source::Codex, "test-thread").await,
        droppen_provider::ApplyOutcome::NotNeeded
    );
    h.writes_nothing().await;
    assert_eq!(h.driver.state.active.as_deref(), Some("turn-1"), "the turn runs on");
}

#[derive(Default)]
struct LiveStoredPicks {
    permission: Mutex<Option<String>>,
    cleared_stale: Mutex<Vec<droppen_provider::StalePicks>>,
}

impl LiveStoredPicks {
    fn set(&self, permission: Option<&str>) {
        *self.permission.lock().unwrap() = permission.map(str::to_owned);
    }

    fn cleared(&self) -> Vec<droppen_provider::StalePicks> {
        self.cleared_stale.lock().unwrap().clone()
    }
}

impl droppen_provider::PermissionPicks for LiveStoredPicks {
    fn fell_back(&self, _source: Source, _id: &str, permission: &str) {
        self.set(Some(permission));
    }

    fn matches_permission(&self, _source: Source, _id: &str, permission: &str) -> bool {
        self.permission.lock().unwrap().as_deref() == Some(permission)
    }

    fn stored_permission(&self, _source: Source, _id: &str) -> Option<String> {
        self.permission.lock().unwrap().clone()
    }

    fn clear_stale_picks(&self, _source: Source, _id: &str, stale: &droppen_provider::StalePicks) {
        self.cleared_stale.lock().unwrap().push(stale.clone());
        let mut held = self.permission.lock().unwrap();
        if stale.permission.as_deref().is_some() && held.as_deref() == stale.permission.as_deref() {
            *held = None;
        }
    }
}

async fn submit_and_ack(h: &mut Harness, turn: &str) -> Value {
    h.driver.submit(0, false).await.unwrap();
    let start = h.request().await;
    assert_eq!(start["method"], "turn/start");
    h.event(json!({"method":"turn/started","params":{"threadId":"test-thread","turn":{"id":turn,"status":"inProgress"}}}))
        .await;
    h.event(json!({"id":start["id"],"result":{"turn":{"id":turn,"status":"inProgress"}}}))
        .await;
    start
}

/// Between-turns change from `full-access` to `read-only`: the next
/// permission-less message sends `sandboxPolicy: {"type": "readOnly"}` and
/// tightens `approvalPolicy` away from `never`.
#[tokio::test]
async fn live_codex_between_turns_permission_change_sends_new_sandbox_policy() {
    let mut h = Harness::new().await;
    h.driver.state.granular_supported = true;
    let stored = Arc::new(LiveStoredPicks::default());
    h.providers.injections().host.attach_picks(stored.clone());
    let (handle, _) = h.handle();

    stored.set(Some("full-access"));
    turn_under(&mut h, "full-access", "turn-1").await;
    turn_ends(&mut h, "turn-1").await;

    stored.set(Some("read-only"));
    h.enqueue("turn 2 without permission").await;
    let start = submit_and_ack(&mut h, "turn-2").await;

    assert_eq!(start["params"]["sandboxPolicy"]["type"], "readOnly");
    assert_ne!(start["params"]["approvalPolicy"], "never");
    assert_eq!(handle.state().permission_mode.as_deref(), Some("read-only"));
}

/// Mid-turn change from `full-access` to `read-only` followed by a
/// permission-less send: once turn 1 ends, turn 2 sends `readOnly`.
#[tokio::test]
async fn live_codex_mid_turn_permission_change_sends_new_sandbox_policy() {
    let mut h = Harness::new().await;
    let stored = Arc::new(LiveStoredPicks::default());
    h.providers.injections().host.attach_picks(stored.clone());

    stored.set(Some("full-access"));
    turn_under(&mut h, "full-access", "turn-1").await;

    stored.set(Some("read-only"));
    h.enqueue("turn 2 mid-turn").await;
    turn_ends(&mut h, "turn-1").await;

    let start = submit_and_ack(&mut h, "turn-2").await;
    assert_eq!(start["params"]["sandboxPolicy"]["type"], "readOnly");
}

/// A permission-less message queued while stored pick is still `full-access`
/// picks up a later change to `read-only` when turn 1 ends.
#[tokio::test]
async fn live_codex_queued_permissionless_message_picks_up_later_permission_change() {
    let mut h = Harness::new().await;
    let stored = Arc::new(LiveStoredPicks::default());
    h.providers.injections().host.attach_picks(stored.clone());

    stored.set(Some("full-access"));
    turn_under(&mut h, "full-access", "turn-1").await;

    // Queued BEFORE user changes stored pick.
    h.enqueue("queued before pick change").await;

    stored.set(Some("read-only"));
    turn_ends(&mut h, "turn-1").await;

    let start = submit_and_ack(&mut h, "turn-2").await;
    assert_eq!(start["params"]["sandboxPolicy"]["type"], "readOnly");
}

/// Steering a permission-less message into an active `full-access` turn after
/// stored pick changed to `read-only` is refused (stays queued, no `turn/steer`
/// written), and the next turn starts under `readOnly`.
#[tokio::test]
async fn live_codex_steer_refused_into_dangerous_turn_when_stored_pick_is_safe() {
    let mut h = Harness::new().await;
    let stored = Arc::new(LiveStoredPicks::default());
    h.providers.injections().host.attach_picks(stored.clone());

    stored.set(Some("full-access"));
    turn_under(&mut h, "full-access", "turn-1").await;

    stored.set(Some("read-only"));
    let qid = h.enqueue("steer attempt").await;

    let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
    h.driver
        .command(Cmd::Queue {
            id: qid,
            steer: true,
            reply: reply_tx,
        })
        .await
        .unwrap();
    let outcome = tokio::time::timeout(Duration::from_secs(2), reply_rx)
        .await
        .expect("steer must be refused immediately without sending turn/steer")
        .unwrap();
    assert!(
        matches!(outcome, QueueOutcome::Refused { .. }),
        "steer into dangerous turn must be refused when stored pick is safe, got {outcome:?}"
    );
    h.writes_nothing().await;

    turn_ends(&mut h, "turn-1").await;
    let start = submit_and_ack(&mut h, "turn-2").await;
    assert_eq!(start["params"]["sandboxPolicy"]["type"], "readOnly");
}

/// Storing a dangerous mode (`full-access`) while the live Codex thread runs
/// in a safe mode (`auto`) must NOT widen the thread on a permission-less send.
#[tokio::test]
async fn live_codex_stored_dangerous_never_widens_safe_process() {
    let mut h = Harness::new().await;
    let stored = Arc::new(LiveStoredPicks::default());
    h.providers.injections().host.attach_picks(stored.clone());
    let (handle, _) = h.handle();

    turn_under(&mut h, "auto", "turn-1").await;
    turn_ends(&mut h, "turn-1").await;

    stored.set(Some("full-access"));
    h.enqueue("must stay safe").await;
    let start = submit_and_ack(&mut h, "turn-2").await;

    assert!(
        start["params"].get("sandboxPolicy").is_none(),
        "must not send dangerFullAccess on permission-less message when live is safe: {start}"
    );
    assert_eq!(handle.state().permission_mode.as_deref(), Some("auto"));
}

/// Without a stored pick, a permission-less message leaves `sandboxPolicy`
/// omitted; an explicit permission on the message still applies unchanged.
#[tokio::test]
async fn live_codex_no_stored_pick_and_explicit_permission_unchanged() {
    let mut h = Harness::new().await;
    let stored = Arc::new(LiveStoredPicks::default());
    h.providers.injections().host.attach_picks(stored.clone());

    turn_under(&mut h, "auto", "turn-1").await;
    turn_ends(&mut h, "turn-1").await;

    // No stored pick: sandboxPolicy omitted.
    h.enqueue("no pick").await;
    let start2 = submit_and_ack(&mut h, "turn-2").await;
    assert!(start2["params"].get("sandboxPolicy").is_none());
    turn_ends(&mut h, "turn-2").await;

    // Explicit permission overrides stored safe pick even when widening.
    stored.set(Some("read-only"));
    let explicit = SendOptions {
        permission: Some("full-access".into()),
        ..Default::default()
    };
    h.enqueue_with("explicit danger", &explicit).await;
    let start3 = submit_and_ack(&mut h, "turn-3").await;
    assert_eq!(start3["params"]["sandboxPolicy"]["type"], "dangerFullAccess");
}

/// Safe-to-safe stored picks apply on Codex (`ApplyNonWidening`).
#[tokio::test]
async fn live_codex_safe_to_safe_applies_stored_pick() {
    let mut h = Harness::new().await;
    let stored = Arc::new(LiveStoredPicks::default());
    h.providers.injections().host.attach_picks(stored.clone());

    turn_under(&mut h, "auto", "turn-1").await;
    turn_ends(&mut h, "turn-1").await;

    stored.set(Some("read-only"));
    h.enqueue("safe to read-only").await;
    let start = submit_and_ack(&mut h, "turn-2").await;
    assert_eq!(start["params"]["sandboxPolicy"]["type"], "readOnly");
}

/// Refusing `turn/start` must NOT bake the stored permission pick into the
/// queued message: when the user tightens the stored pick before retrying, the
/// retried message uses the newly stored pick instead of the old dangerous one.
#[tokio::test]
async fn live_codex_refused_turn_start_does_not_bake_stored_pick_into_queue() {
    let mut h = Harness::new().await;
    let stored = Arc::new(LiveStoredPicks::default());
    h.providers.injections().host.attach_picks(stored.clone());

    stored.set(Some("full-access"));
    turn_under(&mut h, "full-access", "turn-1").await;
    turn_ends(&mut h, "turn-1").await;

    h.enqueue("permissionless retry me").await;
    h.driver.submit(0, false).await.unwrap();
    let first_attempt = h.request().await;
    assert_eq!(first_attempt["method"], "turn/start");
    assert_eq!(first_attempt["params"]["sandboxPolicy"]["type"], "dangerFullAccess");

    // Codex rejects turn/start; the message remains in the queue.
    h.event(json!({"id": first_attempt["id"], "error": {"code": -32000, "message": "temporary refusal"}}))
        .await;
    assert_eq!(h.driver.state.queue.len(), 1);
    assert!(
        h.driver.state.queue[0].permission.is_none(),
        "stored pick must never be written back onto queued message"
    );
    assert!(
        h.driver.state.queue[0].params.get("sandboxPolicy").is_none(),
        "stored sandboxPolicy must never be written back onto queued message"
    );

    // User tightens stored pick to read-only, then retries the queued message.
    stored.set(Some("read-only"));
    h.driver.state.paused = false;
    let retry = submit_and_ack(&mut h, "turn-2").await;
    assert_eq!(retry["params"]["sandboxPolicy"]["type"], "readOnly");
}

/// When the stored permission is unsupported while the live Codex thread is in
/// unnamed `dangerFullAccess`, every permission-less message fails (with a
/// Failed receipt) and is removed from the queue without pausing or clearing
/// the stored pick, so a subsequent explicit safe message still runs.
#[tokio::test]
async fn live_codex_stale_stored_permission_refuses_turn_while_dangerous() {
    use droppen_provider::receipts::{Claim, Kind};
    use droppen_sessions::delivery::ReceiptStatus;

    let mut h = Harness::new().await;
    let stored = Arc::new(LiveStoredPicks::default());
    h.providers.injections().host.attach_picks(stored.clone());
    let receipts = h.driver.runs.host.receipts().clone();
    let receipt_status = |qid: &str| {
        receipts
            .for_session(Source::Codex, "test-thread", droppen_provider::receipts::now_ms())
            .into_iter()
            .find(|r| r.qid.0.as_deref() == Some(qid))
            .map(|r| r.status)
    };
    let enqueue_claimed = |h: &mut Harness, text: &str| {
        let client = new_uuid();
        let now = droppen_provider::receipts::now_ms();
        let Claim::Owned { qid } = receipts.claim(&client, Kind::Message, Source::Codex, Some("test-thread"), now).unwrap() else {
            panic!("claim");
        };
        receipts.complete(&client, "{}", None, now);
        let opts = SendOptions {
            message_id: Some(qid.clone()),
            ..Default::default()
        };
        let msg = message(text, &opts).unwrap();
        h.driver.state.queue.push(msg);
        qid
    };

    stored.set(Some("full-access"));
    turn_under(&mut h, "full-access", "turn-1").await;
    turn_ends(&mut h, "turn-1").await;
    // Clear the friendly name to also exercise unnamed `dangerFullAccess` fallback detection.
    h.driver.state.permission = None;

    stored.set(Some("removed-mode"));
    let qid1 = enqueue_claimed(&mut h, "refused 1");
    let qid2 = enqueue_claimed(&mut h, "refused 2");
    h.enqueue_with(
        "explicit read-only runs",
        &SendOptions {
            permission: Some("read-only".into()),
            ..Default::default()
        },
    )
    .await;

    // Message 1: failed receipt, removed from queue, NOT paused, stored pick preserved, single Skipped notice.
    h.driver.submit(0, false).await.unwrap();
    h.writes_nothing().await;
    assert!(!h.driver.state.paused, "queue must not pause on stale-pick refusal");
    assert_eq!(receipt_status(&qid1), Some(ReceiptStatus::Failed));
    assert!(
        h.driver
            .state
            .injection
            .as_ref()
            .and_then(|i| i.error.0.as_deref())
            .is_some_and(|e| e.contains("removed-mode")),
        "failure reason must name the stale mode"
    );
    assert_eq!(h.driver.state.queue.len(), 2, "failed message 1 must leave queue");
    assert!(stored.cleared().is_empty(), "stored stale pick must remain intact while dangerous");

    // Message 2: also refused and removed from queue (never runs in dangerFullAccess).
    h.driver.submit(0, false).await.unwrap();
    h.writes_nothing().await;
    assert_eq!(receipt_status(&qid2), Some(ReceiptStatus::Failed));
    assert_eq!(h.driver.state.queue.len(), 1, "failed message 2 must leave queue");
    assert!(stored.cleared().is_empty());

    // Message 3: explicit safe permission runs immediately; refusal notice stays visible and deduped.
    let start = submit_and_ack(&mut h, "turn-3").await;
    assert_eq!(start["params"]["sandboxPolicy"]["type"], "readOnly");
    let notices = h.providers.injections().host.session_notices(Source::Codex, "test-thread");
    assert_eq!(notices.len(), 1, "repeated refusals must leave a single notice: {notices:?}");
    assert!(
        notices[0].starts_with("Skipped saved permission mode \"removed-mode\"") && notices[0].contains("full-access"),
        "unexpected Codex refusal notice: {:?}",
        notices[0]
    );
}

/// When the stored permission is unsupported while the live Codex thread is in
/// a safe mode (`auto`), the stale pick is cleared with a notice and the turn
/// proceeds in the live safe mode.
#[tokio::test]
async fn live_codex_stale_stored_permission_clears_and_runs_when_safe() {
    let mut h = Harness::new().await;
    let stored = Arc::new(LiveStoredPicks::default());
    h.providers.injections().host.attach_picks(stored.clone());

    turn_under(&mut h, "auto", "turn-1").await;
    turn_ends(&mut h, "turn-1").await;

    stored.set(Some("removed-mode"));
    h.enqueue("safe thread clears stale pick").await;
    let start = submit_and_ack(&mut h, "turn-2").await;
    assert!(start["params"].get("sandboxPolicy").is_none());
    assert_eq!(
        stored.cleared(),
        vec![droppen_provider::StalePicks {
            permission: Some("removed-mode".into()),
            ..Default::default()
        }]
    );
    assert!(
        h.providers
            .injections()
            .host
            .session_notices(Source::Codex, "test-thread")
            .iter()
            .any(|n| n.contains("removed-mode")),
        "expected stale permission notice"
    );
}
