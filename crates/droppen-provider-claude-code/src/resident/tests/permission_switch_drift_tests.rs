//! What a permission switch that did not settle leaves behind: a process
//! whose mode `live` no longer vouches for is given no message that names a
//! mode, the row goes on showing the mode from before a switch until one
//! commits, and a switch starts only from the mode the process reported.

use super::permission_switch_tests::{
    answer, handled, in_mode, init, measured, named, position, refused, switch_harness, switches, switching, switching_with, ANSWERS,
    INIT_MODEL, REPORT_ONLY, WRONG_MODE,
};
use super::*;
use crate::resident::permission_switch::{PermissionSwitch, Refusal, Settled, SWITCH_TIMEOUT};

// ------------------------------------------------------------ pure parts

/// Each failure that may have moved the process' mode leaves it adrift: no
/// answer or no report in time, an answer naming another mode, a report of
/// another mode after the answer, and a refusal after an earlier request
/// took. Adrift, the row keeps the mode from before, `live` vouches for
/// nothing, and nothing more is switched.
#[test]
fn a_failure_that_may_have_moved_the_mode_leaves_the_process_adrift() {
    type Failure = fn(&mut PermissionSwitch);
    let cases: [(&str, Failure); 5] = [
        ("no answer in time", |switch| {
            switch.timed_out("r1");
        }),
        ("no report in time", |switch| {
            switch.answer(&answer("r1", Some("dontAsk")), Some("plan"));
            switch.timed_out("r1");
        }),
        ("an answer naming another mode", |switch| {
            switch.answer(&answer("r1", Some("default")), Some("plan"));
        }),
        ("a report of another mode", |switch| {
            switch.answer(&answer("r1", Some("dontAsk")), Some("plan"));
            switch.report("auto");
        }),
        // The process reported `acceptEdits` before the refusal: a request
        // this one superseded took.
        ("a refusal after an earlier request took", |switch| {
            switch.answer(&refused("r1", "auto_mode_model"), Some("acceptEdits"));
        }),
    ];
    for (case, fail) in cases {
        let mut switch = named(Some("2.1.353"));
        switch.begin("r1".to_owned(), "dontAsk", "plan");
        fail(&mut switch);
        assert!(!switch.is_pending(), "{case}: settled");
        assert!(switch.is_adrift(), "{case}");
        assert_eq!(switch.shown(), Some("plan"), "{case}: the row keeps the mode from before");
        assert!(!switch.vouches(Some("plan"), Some("plan")), "{case}: live vouches for nothing");
        assert_eq!(switch.refusal(Some("plan"), "acceptEdits"), Some(Refusal::Adrift), "{case}");
    }
}

/// A refusal that moved nothing leaves the mode known: `live` vouches for it
/// again, the row shows the process' own word, and other modes may still be
/// switched to.
#[test]
fn a_refusal_that_moved_nothing_leaves_the_mode_known() {
    let mut switch = named(Some("2.1.353"));
    switch.begin("r1".to_owned(), "auto", "plan");
    assert!(matches!(switch.answer(&refused("r1", "auto_mode_model"), Some("plan")), Some(Settled::Failed { .. })));
    assert!(!switch.is_adrift());
    assert_eq!(switch.shown(), None);
    assert!(switch.vouches(Some("plan"), Some("plan")));
    assert_eq!(switch.refusal(Some("plan"), "dontAsk"), None);
}

/// `live` vouches for a process never switched while it reports `live`'s
/// mode or the CLI's own downgrade at launch, and for one switched only while
/// the two agree; never while a switch is outstanding, when the row holds
/// the mode from before the first of them.
#[test]
fn live_vouches_for_a_switched_process_only_while_it_agrees() {
    assert!(named(Some("2.1.353")).vouches(Some("default"), Some("auto")), "never switched");
    let mut switch = named(Some("2.1.353"));
    switch.begin("r1".to_owned(), "plan", "acceptEdits");
    assert!(!switch.vouches(Some("acceptEdits"), Some("acceptEdits")), "outstanding");
    assert_eq!(switch.shown(), Some("acceptEdits"));
    switch.begin("r2".to_owned(), "dontAsk", "plan");
    assert_eq!(switch.shown(), Some("acceptEdits"), "from before the first switch");
    assert_eq!(switch.answer(&answer("r2", Some("dontAsk")), Some("plan")), None);
    assert_eq!(switch.shown(), Some("acceptEdits"), "the answer alone shows nothing");
    assert_eq!(switch.report("dontAsk"), Some(Settled::Committed("dontAsk".to_owned())));
    assert_eq!(switch.shown(), None, "committed: the process' own word again");
    assert!(switch.vouches(Some("dontAsk"), Some("dontAsk")));
    assert!(!switch.vouches(Some("acceptEdits"), Some("dontAsk")), "switched, and saying otherwise");
}

// ------------------------------------------------------------ the driver

/// The modes the row showed as in force over `window`, each run once.
async fn shown_during(harness: &Harness, window: Duration) -> Vec<Option<String>> {
    let end = tokio::time::Instant::now() + window;
    let mut shown: Vec<Option<String>> = Vec::new();
    while tokio::time::Instant::now() < end {
        let mode = harness.state().permission_mode;
        if shown.last() != Some(&mode) {
            shown.push(mode);
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    shown
}

/// A process in `plan`, which a message wanting `plan` must not reach once
/// it may have left it.
pub(super) async fn in_plan(body: &str) -> Harness {
    switch_harness(
        &init(Some("2.1.353"), "plan"),
        body,
        Adoption {
            live: Some(in_mode(Some("plan"))),
            ..Adoption::default()
        },
    )
    .await
}

/// `needs plan` went to a replacement and never to the first process.
pub(super) async fn restarted_for_plan(harness: &Harness) {
    harness.send_with("needs plan", harness.recipe(in_mode(Some("plan"))));
    until("the restart", || harness.spawns().len() == 1).await;
    until("the message in the replacement", || harness.after().iter().any(|line| line.contains("needs plan"))).await;
    assert!(
        !harness.seen().iter().any(|line| line.contains("needs plan")),
        "never given to the process that may be in acceptEdits: {:?}",
        harness.seen()
    );
}

/// Two quick switches: the first takes, the second is refused. The process
/// is in the first's mode, which `live` never heard of, so a message wanting
/// the mode `live` still names restarts rather than run there.
#[tokio::test]
async fn a_refusal_after_a_superseded_switch_took_restarts_for_the_old_mode() {
    // Both requests are read before either is answered, so the second has
    // superseded the first by the time the first's answer comes.
    let on_switch = r#"k=$((k + 1))
    if [ "$k" = 1 ]; then first="$rid"; first_mode="$mode"
    else
      printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s","response":{"mode":"%s"}}}\n' "$first" "$first_mode"
      printf '{"type":"system","subtype":"status","status":null,"permissionMode":"%s"}\n' "$first_mode"
      printf '{"type":"control_response","response":{"subtype":"error","request_id":"%s","error":"auto mode unavailable for this model","error_code":"auto_mode_model"}}\n' "$rid"
    fi"#;
    let harness = in_plan(&format!("k=0\n{}", switching(on_switch))).await;
    harness.providers().permission_picked(Source::Claude, SESSION, "acceptEdits");
    harness.providers().permission_picked(Source::Claude, SESSION, "auto");
    until("both requests read", || switches(&harness).len() == 2).await;
    restarted_for_plan(&harness).await;
}

/// A switch given up on for want of an answer takes when the answer comes
/// late: a message wanting the mode `live` still names restarts rather than
/// run in a process that has left it.
#[tokio::test]
async fn a_switch_answered_too_late_restarts_for_the_old_mode() {
    let harness = in_plan(&switching(&format!("await_file answer\n    {ANSWERS}"))).await;
    harness.providers().permission_picked(Source::Claude, SESSION, "acceptEdits");
    until("the switch request", || !switches(&harness).is_empty()).await;
    tokio::time::sleep(SWITCH_TIMEOUT + Duration::from_millis(300)).await;
    harness.nudge("answer");
    // The late answer and its report, read before the message goes out.
    tokio::time::sleep(Duration::from_millis(300)).await;
    restarted_for_plan(&harness).await;
}

/// The row says a mode is in force only once both signals did: a report
/// with no answer, or after an answer naming another mode, is never shown —
/// before the switch gives up, or after.
#[tokio::test]
async fn a_report_alone_is_never_shown_as_in_force() {
    for (case, on_switch) in [("report only", REPORT_ONLY), ("wrong mode", WRONG_MODE)] {
        let harness = measured(&switching(on_switch)).await;
        harness.providers().permission_picked(Source::Claude, SESSION, "plan");
        until(case, || !switches(&harness).is_empty()).await;
        let shown = shown_during(&harness, SWITCH_TIMEOUT + Duration::from_millis(500)).await;
        assert_eq!(shown, [Some("acceptEdits".to_owned())], "{case}: plan was never shown");
        assert_eq!(harness.state().requested_permission_mode.as_deref(), Some("acceptEdits"), "{case}");
    }
}

/// A process that has not reported its mode is not switched, whatever it was
/// started with: that is not where it is.
#[tokio::test]
async fn a_process_that_reported_no_mode_is_not_switched() {
    let handshake = format!(
        r#"printf '%s\n' '{{"type":"system","subtype":"init","session_id":"{SESSION}","model":"{INIT_MODEL}","claude_code_version":"2.1.353"}}'"#
    );
    let harness = switch_harness(
        &handshake,
        &switching(ANSWERS),
        Adoption {
            live: Some(in_mode(Some("acceptEdits"))),
            ..Adoption::default()
        },
    )
    .await;
    harness.providers().permission_picked(Source::Claude, SESSION, "plan");
    harness.send_with("needs plan", harness.recipe(in_mode(Some("plan"))));
    until("the restart", || harness.spawns().len() == 1).await;
    assert!(switches(&harness).is_empty(), "{:?}", harness.seen());
}

/// A message steered while a switch is outstanding is refused — it would run
/// in whichever mode wins — and stays queued, to go in once the switch is
/// confirmed.
#[tokio::test]
async fn a_steer_waits_for_the_switch_in_flight() {
    let harness = measured(&switching(&format!("await_file answer\n    {ANSWERS}"))).await;
    harness.providers().permission_picked(Source::Claude, SESSION, "plan");
    until("the switch request", || !switches(&harness).is_empty()).await;
    harness.send("steered while switching");
    until("queued", || harness.state().queued == 1).await;
    let outcome = harness.steer(&harness.qid("steered while switching")).await;
    assert!(matches!(outcome, QueueOutcome::Refused { .. }), "{outcome:?}");
    assert_eq!(harness.state().queued, 1, "still queued");
    assert!(!harness.seen().iter().any(|line| line.contains("steered while switching")));

    harness.nudge("answer");
    until("the message", || harness.seen().iter().any(|line| line.contains("steered while switching"))).await;
    let seen = harness.seen();
    assert!(position(&seen, "set_permission_mode") < position(&seen, "steered while switching"));
    assert!(harness.spawns().is_empty());
}

/// An instant chat has no permission mode to switch: a pick asks claude
/// nothing, whatever the process says of itself.
#[tokio::test]
async fn a_chat_is_not_switched() {
    let harness = switch_harness(
        &init(Some("2.1.353"), "acceptEdits"),
        &switching(ANSWERS),
        Adoption {
            live: Some(Fingerprint {
                chat: true,
                ..Fingerprint::default()
            }),
            ..Adoption::default()
        },
    )
    .await;
    harness.providers().permission_picked(Source::Claude, SESSION, "plan");
    handled(&harness).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(switches(&harness).is_empty(), "{:?}", harness.seen());
}

/// Not even a message that would otherwise run beside background work for
/// want of only its auto-compact window goes to a process left adrift: it
/// waits for the restart like any other.
#[tokio::test]
async fn an_adrift_process_takes_nothing_beside_background_work() {
    let on_message = r#"printf '%s\n' '{"type":"assistant","message":{}}'
    printf '%s\n' '{"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"b1","task_type":"local_bash"}]}'
    printf '%s\n' '{"type":"result","subtype":"success","is_error":false}'"#;
    // A switch is never answered.
    let harness = measured(&switching_with(":", on_message)).await;
    harness.send("start a task");
    until("the task", || {
        let state = harness.state();
        state.phase == Phase::Idle && state.background == 1
    })
    .await;
    harness.providers().permission_picked(Source::Claude, SESSION, "plan");
    until("the switch request", || !switches(&harness).is_empty()).await;
    tokio::time::sleep(SWITCH_TIMEOUT + Duration::from_millis(300)).await;

    let another_window = Fingerprint {
        permission: Some("acceptEdits".to_owned()),
        compact_window: Some(100_000),
        ..Fingerprint::default()
    };
    harness.send_with("another window", harness.recipe(another_window));
    until("parked for the restart", || harness.state().awaiting_background).await;
    assert!(!harness.seen().iter().any(|line| line.contains("another window")), "{:?}", harness.seen());
}

/// A process switched in place that then says it is in another mode than
/// `live` names is not trusted with a message wanting `live`'s, and the row
/// no longer names `live`'s as asked for: that would read as the CLI's own
/// downgrade, which a restart cannot cure.
#[tokio::test]
async fn a_switched_process_saying_another_mode_restarts() {
    let on_message = r#"printf '%s\n' '{"type":"system","subtype":"status","status":null,"permissionMode":"acceptEdits"}'
    printf '%s\n' '{"type":"assistant","message":{}}'
    printf '%s\n' '{"type":"result","subtype":"success","is_error":false}'"#;
    let harness = measured(&switching_with(ANSWERS, on_message)).await;
    harness.providers().permission_picked(Source::Claude, SESSION, "plan");
    until("the switch to commit", || harness.state().requested_permission_mode.as_deref() == Some("plan")).await;
    harness.send_with("first in plan", harness.recipe(in_mode(Some("plan"))));
    until("the process to say acceptEdits", || {
        let state = harness.state();
        state.permission_mode.as_deref() == Some("acceptEdits") && state.phase == Phase::Idle
    })
    .await;
    assert_eq!(harness.state().requested_permission_mode, None, "plan no longer named as asked for");
    harness.send_with("second in plan", harness.recipe(in_mode(Some("plan"))));
    until("the restart", || harness.spawns().len() == 1).await;
    assert!(!harness.seen().iter().any(|line| line.contains("second in plan")), "{:?}", harness.seen());
}

/// Mid-turn, a queued message steered at a process left adrift is refused
/// for a restart rather than written in, and says why.
#[tokio::test]
async fn a_message_is_not_steered_into_an_adrift_process() {
    let on_message = r#"( await_go; rm -f "$GO"
      printf '%s\n' '{"type":"assistant","message":{}}'
      printf '%s\n' '{"type":"result","subtype":"success","is_error":false}' ) &"#;
    let harness = measured(&switching_with(":", on_message)).await;
    harness.send("a long turn");
    until("the turn", || harness.state().phase == Phase::Working).await;
    harness.providers().permission_picked(Source::Claude, SESSION, "plan");
    until("the switch request", || !switches(&harness).is_empty()).await;
    tokio::time::sleep(SWITCH_TIMEOUT + Duration::from_millis(300)).await;

    harness.send_with("steer me", harness.recipe(in_mode(Some("acceptEdits"))));
    until("queued", || harness.state().queued == 1).await;
    let outcome = harness.steer(&harness.qid("steer me")).await;
    assert!(
        matches!(&outcome, QueueOutcome::NeedsRestart { differences } if differences.contains("did not settle")),
        "{outcome:?}"
    );
    assert!(!harness.seen().iter().any(|line| line.contains("steer me")), "{:?}", harness.seen());
    harness.release();
}

/// A mode picked beside a model or effort the process does not run is not
/// switched in place: the session's next message restarts the process for
/// those anyway. Beside what it runs, it is.
#[tokio::test]
async fn a_mode_picked_beside_another_model_or_effort_is_not_switched() {
    let harness = measured(&switching(ANSWERS)).await;
    let picked = |model, effort| droppen_provider::PickedChoice {
        permission: "plan",
        model,
        effort,
    };
    for (case, model, effort) in [("another model", Some("claude-other"), None), ("another effort", None, Some("high"))] {
        harness.providers().choice_picked(Source::Claude, SESSION, picked(model, effort));
        handled(&harness).await;
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(switches(&harness).is_empty(), "{case}: {:?}", harness.seen());
    }
    harness.providers().choice_picked(Source::Claude, SESSION, picked(Some(INIT_MODEL), None));
    until("the switch to commit", || harness.state().requested_permission_mode.as_deref() == Some("plan")).await;
    assert_eq!(switches(&harness).len(), 1, "{:?}", harness.seen());
    assert!(harness.spawns().is_empty());
}
