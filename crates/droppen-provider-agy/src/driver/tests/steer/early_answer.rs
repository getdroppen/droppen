//! agy answers a turn's first prompt as soon as it has a steered one, and goes
//! on with the turn. Nothing that waits for the turn to end may take that
//! answer for its end.

use super::*;

/// A session whose first prompt was answered early, its turn still running
/// until `go`, and a message steered into it.
async fn answered_early<'a>(bench: &'a Bench, text: &str) -> Live<'a> {
    let live = bench.start(text).await;
    live.steered("steered in").await;
    let answers = live.log("answer");
    assert_eq!(answers.len(), 1, "the first prompt is answered: {answers:?}");
    assert_eq!(answers[0]["stop"], "end_turn");
    live
}

/// Long enough for anything set off by the early answer to show.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(400)).await;
}

#[tokio::test]
async fn it_writes_no_turn_end() {
    let bench = Bench::new();
    let live = answered_early(&bench, "wait:go").await;
    settle().await;
    assert_eq!(live.rows_of("turn_end"), Vec::<String>::new());
    let state = live.resident().expect("resident");
    assert_eq!(state.phase, Phase::Working);
    assert!(state.turn_started_at.is_some(), "the turn's clock runs on");
    live.mark("go");
    live.until_at_rest().await;
    assert_eq!(live.rows_of("turn_end"), ["end_turn"]);
    live.close().await;
}

/// The alert is what phone notifications and the `turn_end` status receipts
/// go by.
#[tokio::test]
async fn it_tells_nobody_the_turn_is_over() {
    let bench = Bench::new();
    let live = answered_early(&bench, "wait:go").await;
    settle().await;
    assert_eq!(live.alerts(), 0);
    let handle = bench.agy().agy_runs().handle_for_test(&live.id).expect("handle");
    assert_eq!(handle.injection().expect("run").state, droppen_sessions::InjectionRunState::Running);
    live.mark("go");
    live.until_at_rest().await;
    assert_eq!(live.alerts(), 1);
    live.close().await;
}

#[tokio::test]
async fn it_keeps_the_commands_the_turn_waits_on() {
    let bench = Bench::new();
    let live = bench.start("cmd:build idle:built done:build").await;
    wait_for("the command reported", || live.resident().is_some_and(|state| state.background == 1)).await;
    live.steered("steered in").await;
    settle().await;
    let state = live.resident().expect("resident");
    assert_eq!(state.background, 1, "still running");
    assert_eq!(state.tasks[0].id, "build");
    live.mark("built");
    live.until_at_rest().await;
    assert_eq!(live.resident().map(|state| state.background), Some(0));
    live.close().await;
}

#[tokio::test]
async fn it_does_not_count_the_session_as_idle() {
    let bench = Bench::new();
    bench.agy().agy_runs().set_idle_override(Some(Some(Duration::from_millis(100))));
    let live = answered_early(&bench, "wait:go").await;
    settle().await;
    assert_eq!(live.phase(), Some(Phase::Working), "not retired");
    live.mark("go");
    wait_for("retired once the turn is over", || live.resident().is_none()).await;
    assert_eq!(live.rows_of("turn_end"), ["end_turn"]);
}

#[tokio::test]
async fn it_does_not_let_the_session_be_archived() {
    let bench = Bench::new();
    let live = answered_early(&bench, "wait:go").await;
    settle().await;
    let refused = bench.agy().run().archive(bench.providers.gate(), &live.id).await;
    assert!(refused.expect_err("busy").contains("in progress"));
    live.mark("go");
    live.until_at_rest().await;
    bench.agy().run().archive(bench.providers.gate(), &live.id).await.expect("archived once the turn is over");
}

#[tokio::test]
async fn it_does_not_release_the_queue() {
    let bench = Bench::new();
    let live = answered_early(&bench, "wait:go").await;
    let next = live.queue("the next turn").await;
    settle().await;
    assert_eq!(live.resident().map(|state| state.queued), Some(1));
    assert_eq!(live.texts("prompt"), ["wait:go", "steered in"]);
    live.mark("go");
    live.until_at_rest().await;
    live.assert_delivered_once(&next, "the next turn");
    assert_eq!(live.rows_of("turn_end").len(), 2, "a turn of its own");
    live.close().await;
}
