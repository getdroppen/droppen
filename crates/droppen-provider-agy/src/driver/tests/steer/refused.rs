//! Messages that cannot go into the turn in flight. Each stays in the queue
//! where it was, still to be sent, and runs once when its turn comes.

use droppen_provider::models::TURBO_PERMISSION;

use super::*;

/// What a refusal says, for one that leaves the message for the next turn.
fn reason(outcome: QueueOutcome) -> String {
    match outcome {
        QueueOutcome::Refused { reason } => reason,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

/// `text` waits as it did before anybody asked to steer it, ahead of nothing
/// it was not ahead of.
fn assert_waits(live: &Live<'_>, qid: &str, text: &str) {
    let queue = live.resident().expect("resident").queued_messages;
    let shown: Vec<(&str, bool)> = queue.iter().map(|m| (m.id.as_str(), m.steered)).collect();
    assert!(shown.contains(&(qid, false)), "{text}: {shown:?}");
    assert_eq!(live.receipt(qid), Some(StoredReceipt::Queued), "{text}");
    assert_eq!(live.user_rows(text), 0, "{text}: {:?}", live.rows());
    assert!(live.pending().contains(&(text.to_owned(), false)), "{text}: a restart says it was never sent: {:?}", live.pending());
}

/// An agy too old to take a prompt mid-turn is not sent one, and the answer is
/// what it always was.
#[tokio::test]
async fn an_older_agy_is_not_sent_a_prompt_mid_turn() {
    let bench = Bench::new();
    let marks = [("version", "1.6.6"), ("queues_prompts", "1")];
    let live = bench.start_with("wait:go", &marks, &SendOptions::default()).await;
    let qid = live.queue("for later").await;
    let said = reason(live.steer(&qid).await);
    assert_eq!(said, "Antigravity takes the next message when the turn in flight ends");
    assert_waits(&live, &qid, "for later");
    assert_eq!(live.texts("prompt"), ["wait:go"]);
    live.mark("go");
    live.until_at_rest().await;
    live.assert_delivered_once(&qid, "for later");
    assert_eq!(live.rows_of("turn_end").len(), 2);
    live.close().await;
}

/// While a permission prompt is open agy refuses every prompt, so it is not
/// sent one; the permission prompt stays as it is.
#[tokio::test]
async fn nothing_is_steered_while_a_permission_prompt_is_open() {
    let bench = Bench::new();
    let live = bench.start("ask:deploy wait:go done:deploy").await;
    wait_for("the prompt", || live.resident().is_some_and(|state| state.permission.is_some())).await;
    let qid = live.queue("while it asks").await;
    assert!(reason(live.steer(&qid).await).contains("permission answer"));
    assert_waits(&live, &qid, "while it asks");
    let request = live.resident().and_then(|state| state.permission).expect("the prompt is still open");

    let allow = droppen_provider::PermissionReply::Select("allow".into());
    bench.agy().run().respond_permission(&live.id, &request, allow, None).await;
    wait_for("the command runs", || live.resident().is_some_and(|state| state.permission.is_none())).await;
    assert_eq!(live.steer(&qid).await, QueueOutcome::Done, "answered, it can go in");
    live.mark("go");
    live.until_at_rest().await;
    live.assert_delivered_once(&qid, "while it asks");
    live.close().await;
}

/// agy refuses a prompt itself, as when it asks for a permission just as the
/// message comes: the message goes back to its place in the queue, and its
/// turn is not over.
#[tokio::test]
async fn a_message_agy_refuses_goes_back_to_its_place() {
    let bench = Bench::new();
    let live = bench.start("wait:go").await;
    let ahead = live.queue("ahead").await;
    let qid = live.queue("refused once").await;
    let behind = live.queue("behind").await;
    live.mark("refuse_next");
    assert!(reason(live.steer(&qid).await).contains("Can't add this prompt"));
    assert_waits(&live, &qid, "refused once");
    let order: Vec<String> = live.resident().expect("resident").queued_messages.into_iter().map(|m| m.id).collect();
    assert_eq!(order, [ahead.clone(), qid.clone(), behind.clone()]);
    assert_eq!((live.phase(), live.alerts()), (Some(Phase::Working), 0));

    live.mark("go");
    live.until_at_rest().await;
    assert_eq!(live.texts("read"), ["wait:go", "ahead", "refused once", "behind"]);
    live.assert_delivered_once(&qid, "refused once");
    assert_eq!(live.rows_of("error"), Vec::<String>::new());
    live.close().await;
}

/// A message agy cannot read at all is refused mid-turn, and says why in the
/// conversation when its own turn comes, as it did before.
#[tokio::test]
async fn a_message_agy_cannot_read_fails_in_a_turn_of_its_own() {
    let bench = Bench::new();
    let live = bench.start("wait:go").await;
    let qid = live.queue("INVALID words").await;
    assert_eq!(reason(live.steer(&qid).await), "Invalid prompt: prompt[0]");
    assert_waits(&live, &qid, "INVALID words");
    live.mark("go");
    live.until_at_rest().await;
    assert_eq!(live.reads("INVALID words"), 0);
    assert_eq!(live.user_rows("INVALID words"), 1);
    assert_eq!(live.rows_of("error"), ["Invalid prompt: prompt[0]"]);
    assert_eq!(live.rows_of("turn_end"), ["end_turn"], "the first turn's");
    live.close().await;
}

/// A message that asks for something the running turn does not have waits for
/// a turn of its own: agy would run it as the turn runs.
#[tokio::test]
async fn a_message_for_other_settings_waits_for_its_own_turn() {
    let bench = Bench::new();
    let logins = bench.logins(1).await;
    let live = bench.start("wait:go").await;
    let some = |value: &str| Some(value.to_owned());
    let settings = [
        ("another model", SendOptions { model: some("model-b"), ..SendOptions::default() }),
        ("another effort", SendOptions { effort: some("high"), ..SendOptions::default() }),
        ("another mode", SendOptions { permission: some("plan"), ..SendOptions::default() }),
    ];
    let mut waiting = Vec::new();
    for (text, options) in settings {
        let qid = live.queue_with(text, options).await;
        assert!(reason(live.steer(&qid).await).contains("asks for others"), "{text}");
        assert_waits(&live, &qid, text);
        waiting.push((qid, text));
    }
    let restarts = [
        ("with Turbo", SendOptions { permission: some(TURBO_PERMISSION), ..SendOptions::default() }, "Turbo on"),
        ("another login", on_account(&logins[0]), "another account"),
    ];
    for (text, options, wants) in restarts {
        let qid = live.queue_with(text, options).await;
        match live.steer(&qid).await {
            QueueOutcome::NeedsRestart { differences } => assert_eq!(differences, wants, "{text}"),
            other => panic!("{text}: {other:?}"),
        }
        assert_waits(&live, &qid, text);
        waiting.push((qid, text));
    }
    assert_eq!(live.texts("prompt"), ["wait:go"], "agy was sent none of them");

    // One that asks for what the turn has goes in.
    let same = SendOptions {
        model: some("model-a"),
        effort: some("low"),
        permission: some("auto"),
        ..SendOptions::default()
    };
    let qid = live.queue_with("the same settings", same).await;
    // Sending to another login bound the session to it.
    let bound = bench.providers.injections().host.accounts.clone();
    bound.bind_session_account(&live.id, None, AccountProvider::Agy).await.expect("back to the machine's own login");
    assert_eq!(live.steer(&qid).await, QueueOutcome::Done);
    live.mark("go");
    live.until_at_rest().await;
    live.assert_delivered_once(&qid, "the same settings");
    for (qid, text) in &waiting {
        live.assert_delivered_once(qid, text);
    }
    live.close().await;
}

/// Under Turbo, a message that asks for a safer mode is not run with every
/// tool allowed: it waits for a process without Turbo.
#[tokio::test]
async fn a_message_with_a_safer_mode_is_not_steered_into_a_turbo_turn() {
    let bench = Bench::new();
    let with = |mode: &str| SendOptions {
        permission: Some(mode.to_owned()),
        ..SendOptions::default()
    };
    let live = bench.start_with("wait:go", &[], &with(TURBO_PERMISSION)).await;
    let qid = live.queue_with("carefully", with("auto")).await;
    match live.steer(&qid).await {
        QueueOutcome::NeedsRestart { differences } => assert_eq!(differences, "Turbo off"),
        other => panic!("{other:?}"),
    }
    assert_waits(&live, &qid, "carefully");
    live.mark("go");
    live.until_at_rest().await;
    live.assert_delivered_once(&qid, "carefully");
    let turbo: Vec<bool> = live.log("prompt").iter().map(|entry| entry["turbo"] == true).collect();
    assert_eq!(turbo, [true, false]);
    live.close().await;
}

/// New MCP servers need a new process, which starts between turns.
#[tokio::test]
async fn nothing_is_steered_while_the_mcp_servers_are_out_of_date() {
    let bench = Bench::new();
    let live = bench.start("wait:go").await;
    bench.agy().agy_runs().handle_for_test(&live.id).expect("handle").refresh_mcp();
    let qid = live.queue("after the servers").await;
    match live.steer(&qid).await {
        QueueOutcome::NeedsRestart { differences } => assert_eq!(differences, "the current MCP servers"),
        other => panic!("{other:?}"),
    }
    assert_waits(&live, &qid, "after the servers");
    live.mark("go");
    live.until_at_rest().await;
    live.assert_delivered_once(&qid, "after the servers");
    live.close().await;
}

/// A turn being stopped takes nothing more, and a message no longer in the
/// queue is not there to steer.
#[tokio::test]
async fn nothing_is_steered_into_a_turn_being_stopped() {
    let bench = Bench::new();
    let live = bench.start_with("wait:go", &[("ignore_cancel", "1")], &SendOptions::default()).await;
    let qid = live.queue("after the stop").await;
    assert!(bench.agy().run().interrupt(&live.id));
    wait_for("agy told to stop", || live.log("cancel").len() == 1).await;
    assert_eq!(reason(live.steer(&qid).await), "the turn in flight is being stopped");
    assert_waits(&live, &qid, "after the stop");
    assert_eq!(live.steer("nowhere").await, QueueOutcome::Unknown);
    live.mark("go");
    live.until_at_rest().await;
    live.assert_delivered_once(&qid, "after the stop");
    live.close().await;
}

/// A message agy read nothing of is not agy's, and agy can be sent more: it
/// waits, and is sent when the turn is over.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_message_agy_has_no_room_for_waits_for_its_own_turn() {
    let bench = Bench::new();
    let live = bench.start_with("wait:go", &[("full_after", "1")], &SendOptions::default()).await;
    wait_for("agy's input full", || live.log("full").len() == 1).await;
    let qid = live.queue("kept whole").await;
    assert_eq!(live.steer(&qid).await, QueueOutcome::Unreachable);
    assert_waits(&live, &qid, "kept whole");

    live.mark("reads_on");
    live.mark("go");
    live.until_at_rest().await;
    live.assert_delivered_once(&qid, "kept whole");
    assert_eq!(live.rows_of("turn_end").len(), 2, "{:?}", live.rows());
    live.close().await;
}
