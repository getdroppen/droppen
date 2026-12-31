//! agy stops a turn on an error and leaves the prompt of the steered message
//! it has not read open. Once quiet, it is sent another prompt, or the turn is
//! ended; each message is read once, and a turn that only waits is let be.

use droppen_sessions::InjectionRunState;

use super::*;

/// Longer than a turn is quiet here before something is done about it.
const LONG_ENOUGH: Duration = Duration::from_millis(2500);

/// How agy is told to go on.
const TOLD: &str = "The last step ended in an error.";

const FAILED: &str = "content safety filters";

/// A session whose turn runs `opening` up to its end with `text` steered in
/// and not read. Its id.
async fn stopped_on<'a>(bench: &'a Bench, opening: &str, text: &str) -> (Live<'a>, String) {
    let live = bench.start(opening).await;
    let qid = live.steered(text).await;
    live.mark("go");
    wait_for("agy says why it stopped", || live.said().contains('\u{26a0}')).await;
    (live, qid)
}

impl Live<'_> {
    /// How often agy was told to go on.
    fn told(&self) -> usize {
        self.texts("prompt").iter().filter(|text| text.starts_with(TOLD)).count()
    }

    /// The prompts agy was sent, the one that tells it to go on as `go on`.
    fn sent(&self) -> Vec<String> {
        let prompts = self.texts("prompt").into_iter();
        prompts.map(|text| if text.starts_with(TOLD) { "go on".to_owned() } else { text }).collect()
    }
}

/// agy is told to go on, once: it reads the message it left, in the same turn.
#[tokio::test]
async fn a_turn_stopped_on_an_error_is_told_to_go_on_and_reads_the_message() {
    let bench = Bench::new();
    let (live, qid) = stopped_on(&bench, "wait:go fail", "say:answered").await;
    assert_eq!((live.phase(), live.alerts()), (Some(Phase::Working), 0), "the turn is not over");
    live.until_at_rest().await;

    assert_eq!(live.sent(), ["wait:go fail", "say:answered", "go on"]);
    live.assert_delivered_once(&qid, "say:answered");
    assert!(live.said().contains(FAILED) && live.said().contains("answered"), "{}", live.said());
    assert_eq!(live.rows_of("user"), ["wait:go fail", "say:answered"], "nobody said the word to go on");
    let notices = live.rows_of("notice");
    assert_eq!(notices, ["Antigravity stopped on an error; Droppen told it to go on"]);
    assert_eq!((live.rows_of("turn_end").len(), live.alerts()), (1, 1), "{:?}", live.rows());
    live.close().await;
}

/// The message that waits first is sent instead, and those behind it wait on.
#[tokio::test]
async fn a_message_that_waits_is_sent_instead_of_a_word_to_go_on() {
    let bench = Bench::new();
    let live = bench.start("wait:go fail").await;
    let steered = live.steered("say:steered").await;
    let next = live.queue("say:next").await;
    let last = live.queue("say:last").await;
    live.mark("go");
    live.until_at_rest().await;

    assert_eq!(live.sent(), ["wait:go fail", "say:steered", "say:next", "say:last"]);
    assert_eq!(live.texts("read"), ["wait:go fail", "say:steered", "say:next", "say:last"]);
    for (qid, text) in [(&steered, "say:steered"), (&next, "say:next"), (&last, "say:last")] {
        live.assert_delivered_once(qid, text);
    }
    assert_eq!(live.rows_of("notice"), Vec::<String>::new());
    assert_eq!((live.rows_of("turn_end").len(), live.alerts()), (2, 2), "the last had a turn of its own");
    live.close().await;
}

/// While the message that waited is on its way, asking for it says it is
/// steered, and one asked for behind it goes in after it, or waits when the
/// turn is stopped first.
#[tokio::test]
async fn a_message_sent_unasked_counts_as_steered_like_any_other() {
    let bench = Bench::new();
    let of = |stopped: bool| {
        let bench = &bench;
        async move {
            let live = bench.start("wait:go fail").await;
            live.steered("say:steered").await;
            let first = live.queue("wait:first").await;
            let behind = live.queue("say:behind").await;
            live.mark_with("slow_answer", if stopped { "60000" } else { "800" });
            live.mark("go");
            wait_for("the first that waits sent", || live.texts("prompt").len() == 3).await;
            assert_eq!(live.steer(&first).await, QueueOutcome::AlreadySteered);
            let (outcome, ()) = tokio::join!(live.steer(&behind), async {
                if stopped {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    assert!(bench.agy().run().interrupt(&live.id));
                }
            });
            assert_eq!(matches!(outcome, QueueOutcome::Refused { .. }), stopped, "{outcome:?}");
            assert_eq!(outcome == QueueOutcome::Done, !stopped, "{outcome:?}");
            live.mark("first");
            live.until_at_rest().await;
            assert_eq!(live.sent(), ["wait:go fail", "say:steered", "wait:first", "say:behind"]);
            live.assert_delivered_once(&first, "wait:first");
            live.assert_delivered_once(&behind, "say:behind");
            assert_eq!(live.rows_of("turn_end").len(), 1 + usize::from(stopped), "{:?}", live.rows());
            live.close().await;
        }
    };
    tokio::join!(of(false), of(true));
}

/// A message the turn cannot take keeps its place: agy is told to go on.
#[tokio::test]
async fn a_message_that_does_not_fit_the_turn_waits_on() {
    let bench = Bench::new();
    let live = bench.start("wait:go fail").await;
    let steered = live.steered("say:steered").await;
    let model = SendOptions {
        model: Some("model-b".to_owned()),
        ..SendOptions::default()
    };
    let other = live.queue_with("say:other", model).await;
    let refused = live.queue("INVALID").await;
    live.mark("go");
    live.until_at_rest().await;
    assert_eq!(live.sent(), ["wait:go fail", "say:steered", "go on", "say:other", "INVALID"]);
    live.assert_delivered_once(&steered, "say:steered");
    live.assert_delivered_once(&other, "say:other");
    assert_eq!((live.receipt(&refused), live.user_rows("INVALID")), (Some(StoredReceipt::Sent), 1));
    live.close().await;
}

/// One agy refuses goes back to its place, and agy is told to go on.
#[tokio::test]
async fn a_message_agy_refuses_is_followed_by_a_word_to_go_on() {
    let bench = Bench::new();
    let live = bench.start("wait:go fail").await;
    let steered = live.steered("say:steered").await;
    let refused = live.queue("INVALID").await;
    live.mark("go");
    live.until_at_rest().await;
    assert_eq!(live.sent(), ["wait:go fail", "say:steered", "INVALID", "go on", "INVALID"]);
    live.assert_delivered_once(&steered, "say:steered");
    assert_eq!(live.user_rows("INVALID"), 1, "in the turn of its own: {:?}", live.rows());
    assert_eq!((live.receipt(&refused), live.pending()), (Some(StoredReceipt::Sent), vec![]));
    live.close().await;
}

/// A command, or a timer, that runs on is what the turn waits for. Once it
/// ends and agy says nothing about it, agy is told to go on.
#[tokio::test]
async fn a_turn_that_waits_on_what_it_started_is_let_be() {
    let bench = Bench::new();
    let of = |opening: &'static str| {
        let bench = &bench;
        async move {
            let (live, qid) = stopped_on(bench, opening, "say:steered").await;
            tokio::time::sleep(LONG_ENOUGH).await;
            assert_eq!(live.sent(), [opening, "say:steered"], "nothing is said to agy meanwhile");
            assert_eq!((live.phase(), live.alerts()), (Some(Phase::Working), 0));
            live.mark("ended");
            live.until_at_rest().await;
            assert_eq!(live.told(), 1, "{opening}");
            live.assert_delivered_once(&qid, "say:steered");
            live.close().await;
        }
    };
    tokio::join!(
        of("cmd:build wait:go fail"),
        of("timer:nap wait:go fail"),
        of("cron:watch wait:go fail"),
        of("daemon:server cmd:build wait:go fail"),
    );
}

/// A command that is meant to stay up holds no turn open, so it does not keep
/// one standing still either. It runs on, and is shown as it was.
#[tokio::test]
async fn a_daemon_does_not_keep_a_turn_standing_still() {
    let bench = Bench::new();
    let (live, qid) = stopped_on(&bench, "daemon:server wait:go fail", "wait:shown say:steered").await;
    wait_for("agy at work again", || live.said().contains("(wait:shown)")).await;
    assert_eq!(live.told(), 1);
    let tasks = live.resident().expect("resident").tasks;
    assert_eq!(tasks.iter().map(|task| task.id.as_str()).collect::<Vec<_>>(), ["server"]);
    live.mark("shown");
    live.until_at_rest().await;
    live.assert_delivered_once(&qid, "wait:shown say:steered");
    assert_eq!(live.rows_of("tool_result"), Vec::<String>::new(), "nobody ended it");
    assert_eq!((live.rows_of("turn_end").len(), live.alerts()), (1, 1));
    live.close().await;
}

/// agy says nothing for as long as it waits, on a sub-agent say, and nothing
/// shows that it does. Neither that, nor an error it went on after, nor one in
/// a turn nobody steered, is a reason to say anything to it.
#[tokio::test]
async fn a_turn_that_is_only_quiet_is_let_be() {
    let bench = Bench::new();
    let of = |opening: &'static str, steered: Option<&'static str>| {
        let bench = &bench;
        async move {
            let live = bench.start(opening).await;
            if let Some(text) = steered {
                live.steered(text).await;
                wait_for("agy has read it", || live.reads(text) == 1).await;
            }
            tokio::time::sleep(LONG_ENOUGH).await;
            assert_eq!(live.told(), 0, "{opening}");
            assert_eq!((live.phase(), live.alerts()), (Some(Phase::Working), 0), "{opening}");
            live.mark("go");
            live.until_at_rest().await;
            assert_eq!((live.told(), live.rows_of("turn_end").len(), live.alerts()), (0, 1, 1), "{opening}");
            live.close().await;
        }
    };
    tokio::join!(
        of("say:waiting idle:go", Some("say:steered")),
        of("say:waiting idle:go", Some("warn say:on")),
        of("warn idle:go", None),
    );
}

/// The login runs out of quota before the message is read: the session moves
/// to the other one, once, with both requests, and the spent login is asked
/// nothing more.
#[tokio::test]
async fn a_limit_before_a_message_is_read_moves_the_session_once() {
    let bench = Bench::new();
    let logins = bench.logins(2).await;
    let live = bench.start_with("wait:go banner", &[], &on_account(&logins[0])).await;
    let qid = live.steered("say:steered").await;
    live.mark("go");
    wait_for("the session on its other account", || live.said().contains("went through")).await;
    live.until_at_rest().await;

    let prompts = live.texts("prompt");
    assert_eq!(prompts.len(), 3, "{prompts:?}");
    assert_eq!(live.told(), 0);
    let asked = prompts[2].split_once(":\n\n1. ").map(|(_, list)| list);
    assert_eq!(asked, Some("wait:go banner\n\n2. say:steered"), "{}", prompts[2]);
    assert_eq!(live.rows_of("session_switch").len(), 1);
    assert_eq!((live.reads("say:steered"), live.user_rows("say:steered")), (0, 1), "asked for in the list alone");
    assert_eq!((live.receipt(&qid), live.pending(), live.alerts()), (Some(StoredReceipt::Sent), vec![], 1));
    live.close().await;
}

/// Out of quota right after it was told to go on: the limit is what the turn
/// ends on, not the error before it, and the word to go on is no request.
#[tokio::test]
async fn a_limit_after_the_word_to_go_on_moves_the_session_too() {
    let bench = Bench::new();
    let logins = bench.logins(2).await;
    let live = bench.start_with("wait:go fail", &[], &on_account(&logins[0])).await;
    let qid = live.steered("banner second").await;
    live.mark("go");
    wait_for("the session on its other account", || live.rows_of("session_switch").len() == 1).await;
    live.until_at_rest().await;
    let prompts = live.sent();
    assert_eq!(prompts[..3], ["wait:go fail", "banner second", "go on"]);
    assert_eq!(prompts.len(), 4, "{prompts:?}");
    let asked = prompts[3].split_once(":\n\n1. ").map(|(_, list)| list);
    assert_eq!(asked, Some("wait:go fail\n\n2. banner second"), "{}", prompts[3]);
    assert_eq!((live.receipt(&qid), live.user_rows("banner second"), live.alerts()), (Some(StoredReceipt::Sent), 1, 1));
    live.close().await;
}

/// With no login to move to, the turn ends on the limit. agy still has the
/// message, and reads it with the next.
#[tokio::test]
async fn a_limit_with_no_other_login_ends_the_turn_and_loses_nothing() {
    let bench = Bench::new();
    std::fs::write(bench.home.path().join("bin/limited"), "*").expect("limited");
    let live = bench.start("wait:go banner").await;
    let steered = live.steered("say:steered").await;
    let next = live.queue("say:next").await;
    live.mark("go");
    wait_for("the next message read", || live.reads("say:next") == 1).await;
    live.until_at_rest().await;
    assert_eq!(live.sent(), ["wait:go banner", "say:steered", "say:next"]);
    assert_eq!(live.texts("read"), ["wait:go banner", "say:steered", "say:next"]);
    live.assert_delivered_once(&steered, "say:steered");
    live.assert_delivered_once(&next, "say:next");
    let ends = bench.alerts.ends();
    assert_eq!(ends.iter().map(|(outcome, ..)| *outcome).collect::<Vec<_>>(), [InjectionRunState::Failed, InjectionRunState::Ok]);
    live.close().await;
}

/// The turn's one failure, as whoever waits for it is told.
fn assert_gave_up(live: &Live<'_>) {
    let why = "Antigravity stopped on an error and did not go on".to_owned();
    assert_eq!(live.rows_of("error"), [why.clone()], "{:?}", live.rows());
    let ends = live.bench.alerts.ends();
    assert_eq!(ends, [(InjectionRunState::Failed, Some(why), false)], "nobody stopped it");
}

/// agy does nothing about the word to go on either: the turn is stopped and
/// fails. The message is not sent again, and the session goes on.
#[tokio::test]
async fn a_turn_that_does_not_go_on_is_stopped() {
    let bench = Bench::new();
    let (live, qid) = stopped_on(&bench, "wait:go fail", "say:steered").await;
    live.mark("ignore_prompts");
    live.until_at_rest().await;
    assert_eq!(live.sent(), ["wait:go fail", "say:steered", "go on"]);
    assert_eq!(live.log("cancel").len(), 1);
    assert_gave_up(&live);
    assert_eq!((live.receipt(&qid), live.user_rows("say:steered"), live.pending()), (Some(StoredReceipt::Sent), 1, vec![]));

    std::fs::remove_file(live.work.join("ignore_prompts")).expect("agy listens again");
    let options = SendOptions::default();
    bench.providers.send_to_session(Source::Agy, &live.id, None, "next", &options).await.expect("sent");
    wait_for("the next message read", || live.reads("next") == 1).await;
    live.until_at_rest().await;
    live.assert_delivered_once(&qid, "say:steered");
    live.close().await;
}

/// agy that does not heed the cancel either is ended, and one may exit on it:
/// the turn failed all the same. When somebody stops it meanwhile, with the
/// button or with a message that is to run next, it was stopped.
#[tokio::test]
async fn a_turn_given_up_on_is_told_as_stopped_only_when_somebody_stopped_it() {
    let of = |mark: &'static str, by: Option<&'static str>| async move {
        let bench = Bench::new();
        let (live, qid) = stopped_on(&bench, "wait:go fail", "say:steered").await;
        live.mark("ignore_prompts");
        live.mark(mark);
        if let Some(by) = by {
            wait_for("the turn given up on", || live.log("cancel").len() == 1).await;
            if by == "button" {
                assert!(bench.agy().run().interrupt(&live.id));
            } else {
                let options = SendOptions {
                    interrupt: true,
                    ..SendOptions::default()
                };
                live.queue_with("instead", options).await;
            }
        }
        wait_for("the session's agy gone", || live.resident().is_none()).await;
        let errors = live.rows_of("error");
        let why = match (by, mark) {
            (Some("button"), _) => "Antigravity stopped by force",
            (Some(_), _) => "Antigravity did not stop after cancel",
            (None, "ignore_cancel") => "Antigravity stopped on an error and did not go on",
            _ => "Antigravity exited during the turn",
        };
        assert!(errors[0].contains(why), "{mark}, {by:?}: {errors:?}");
        let ends = bench.alerts.ends();
        assert_eq!(ends.len(), 1, "{ends:?}");
        assert_eq!((ends[0].0, ends[0].2), (InjectionRunState::Failed, by.is_some()), "{mark}, {by:?}: {ends:?}");
        assert_eq!((live.receipt(&qid), live.user_rows("say:steered"), live.pending()), (Some(StoredReceipt::Sent), 1, vec![]));
    };
    tokio::join!(
        of("ignore_cancel", None),
        of("exit_on_cancel", None),
        of("ignore_cancel", Some("button")),
        of("ignore_cancel", Some("message")),
    );
}

/// The prompt left open ends in an error once agy is told to go on: agy is at
/// work on the next, and may be for long without a word.
#[tokio::test]
async fn an_error_from_the_prompt_left_open_is_no_refusal_to_go_on() {
    let bench = Bench::new();
    let (live, qid) = stopped_on(&bench, "wait:go fail", "hush:over").await;
    live.mark("fail_earlier");
    wait_for("that prompt's error", || live.rows_of("error").len() == 1).await;
    tokio::time::sleep(LONG_ENOUGH).await;
    assert_eq!((live.log("cancel").len(), live.phase(), live.alerts()), (0, Some(Phase::Working), 0));
    live.mark("over");
    live.until_at_rest().await;
    assert_eq!(live.sent(), ["wait:go fail", "hush:over", "go on"]);
    live.assert_delivered_once(&qid, "hush:over");
    assert_eq!((live.rows_of("turn_end").len(), live.alerts()), (1, 1));
    live.close().await;
}

/// agy refuses the word to go on itself: the turn stands as still as before,
/// so it is stopped rather than left.
#[tokio::test]
async fn a_word_to_go_on_that_agy_refuses_does_not_leave_the_turn_for_ever() {
    let bench = Bench::new();
    let (live, qid) = stopped_on(&bench, "wait:go fail", "say:steered").await;
    live.mark("refuse_next");
    live.until_at_rest().await;
    assert_eq!(live.sent(), ["wait:go fail", "say:steered", "go on"]);
    assert_eq!(live.log("cancel").len(), 1);
    let ends = bench.alerts.ends();
    assert_eq!(ends.iter().map(|end| (end.0, end.2)).collect::<Vec<_>>(), [(InjectionRunState::Failed, false)]);
    assert_eq!((live.receipt(&qid), live.user_rows("say:steered")), (Some(StoredReceipt::Sent), 1));
    live.close().await;
}

/// A turn is told to go on once. One that stops again is stopped for good.
#[tokio::test]
async fn a_turn_that_stops_again_is_not_told_again() {
    let bench = Bench::new();
    let (live, first) = stopped_on(&bench, "wait:go fail", "wait:again fail").await;
    wait_for("agy at work again", || live.said().contains("(wait:again)")).await;
    let second = live.steered("say:second").await;
    live.mark("again");
    live.until_at_rest().await;
    assert_eq!(live.sent(), ["wait:go fail", "wait:again fail", "go on", "say:second"]);
    assert_gave_up(&live);
    for (qid, text) in [(&first, "wait:again fail"), (&second, "say:second")] {
        assert_eq!((live.receipt(qid), live.user_rows(text)), (Some(StoredReceipt::Sent), 1), "{text}");
    }
    live.close().await;
}

/// A stop ends the turn as any other. agy is told nothing after it, however
/// long it takes to stop.
#[tokio::test]
async fn a_turn_that_stands_still_can_be_stopped() {
    let bench = Bench::new();
    let of = |heeds: bool| {
        let bench = &bench;
        async move {
            let (live, qid) = stopped_on(bench, "wait:go fail", "say:steered").await;
            if !heeds {
                live.mark("ignore_cancel");
            }
            assert!(bench.agy().run().interrupt(&live.id));
            tokio::time::sleep(LONG_ENOUGH).await;
            assert_eq!(live.at_rest(), heeds);
            live.until_at_rest().await;
            assert_eq!(live.sent(), ["wait:go fail", "say:steered"]);
            assert_eq!(live.rows_of("turn_end").len(), usize::from(heeds), "{:?}", live.rows());
            assert_eq!((live.receipt(&qid), live.user_rows("say:steered")), (Some(StoredReceipt::Sent), 1));
            live.close().await;
        }
    };
    tokio::join!(of(true), of(false));
}
