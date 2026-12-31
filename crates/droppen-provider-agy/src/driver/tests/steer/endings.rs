//! The ways a turn with a steered message in it ends. The message is never
//! sent again once agy may have it, and never lost without a word.

use super::*;

/// Stopped after agy took the message and before the model read it: one
/// cancelled turn. agy keeps the message and reads it with the next one, so it
/// is not sent again.
#[tokio::test]
async fn a_stop_after_agy_took_a_message_does_not_send_it_again() {
    let bench = Bench::new();
    let live = bench.start("cmd:build wait:go").await;
    let qid = live.steered("taken, not read").await;
    assert!(bench.agy().run().interrupt(&live.id));
    live.until_at_rest().await;
    assert_eq!(live.reads("taken, not read"), 0);
    assert_eq!((live.rows_of("turn_end"), live.alerts()), (vec!["cancelled".to_owned()], 1));
    assert_eq!(live.log("cancel").len(), 1, "one stop for the whole turn");
    assert_eq!(live.rows_of("tool_result"), ["build"]);
    assert_eq!(live.resident().map(|state| state.background), Some(0));
    assert_eq!(live.texts("prompt").len(), 2, "not sent again");

    let next = live.bench.providers.send_to_session(Source::Agy, &live.id, None, "go on", &SendOptions::default()).await;
    assert!(!next.expect("sent").queued);
    wait_for("the next turn", || live.alerts() == 2).await;
    assert_eq!(live.texts("read"), ["cmd:build wait:go", "taken, not read", "go on"]);
    live.assert_delivered_once(&qid, "taken, not read");
    live.close().await;
}

/// Stopped so close behind the message that agy cancels both prompts. agy
/// still has the message, and reads it with the next one.
#[tokio::test]
async fn a_stop_right_behind_a_message_does_not_send_it_again() {
    let bench = Bench::new();
    let live = bench.start_with("wait:go", &[("slow_answer", "60000")], &SendOptions::default()).await;
    let qid = live.queue("just ahead of the stop").await;
    let (outcome, ()) = tokio::join!(live.steer(&qid), async {
        wait_for("agy has the prompt", || live.texts("prompt").len() == 2).await;
        assert!(bench.agy().run().interrupt(&live.id));
    });
    assert_eq!(outcome, QueueOutcome::Done);
    live.until_at_rest().await;
    let stops: Vec<_> = live.log("answer").iter().map(|answer| answer["stop"].clone()).collect();
    assert_eq!(stops, ["cancelled", "cancelled"]);
    assert_eq!((live.rows_of("turn_end"), live.alerts()), (vec!["cancelled".to_owned()], 1));
    assert_eq!(live.texts("prompt").len(), 2, "not sent again");

    let next = live.bench.providers.send_to_session(Source::Agy, &live.id, None, "go on", &SendOptions::default()).await;
    assert!(!next.expect("sent").queued);
    wait_for("the next turn", || live.alerts() == 2).await;
    live.assert_delivered_once(&qid, "just ahead of the stop");
    live.close().await;
}

/// Said of a turn whose agy is gone: the messages it was sent are in the
/// conversation with what happened after them, and none is sent again.
fn assert_told(live: &Live<'_>, qid: &str, text: &str, why: &str) {
    let rows = live.rows();
    let at = |kind: &str, said: &str| rows.iter().position(|(row, text)| row == kind && text.contains(said));
    let (sent, failed) = (at("user", text).expect("in the conversation"), at("error", why).expect("told"));
    assert!(sent < failed, "{rows:?}");
    assert_eq!(live.user_rows(text), 1);
    assert_eq!((live.rows_of("error").len(), live.rows_of("turn_end").len(), live.alerts()), (1, 0, 1), "{rows:?}");
    assert_eq!(live.receipt(qid), Some(StoredReceipt::Sent));
    assert_eq!(live.pending(), []);
    assert_eq!(live.texts("prompt").len(), 2);
}

#[tokio::test]
async fn agy_exiting_with_a_message_it_took_is_told_after_it() {
    let bench = Bench::new();
    let live = bench.start("wait:go exit").await;
    let qid = live.steered("before the exit").await;
    live.mark("go");
    wait_for("the session's agy gone", || live.resident().is_none()).await;
    assert_told(&live, &qid, "before the exit", "synthetic exit");
}

/// agy gone before it gave a sign of the message: it may have it.
#[tokio::test]
async fn agy_exiting_before_a_sign_of_a_message_is_told_after_it() {
    let bench = Bench::new();
    let live = bench.start_with("wait:go exit", &[("slow_answer", "60000")], &SendOptions::default()).await;
    let qid = live.queue("no sign yet").await;
    let (outcome, ()) = tokio::join!(live.steer(&qid), async {
        wait_for("agy has the prompt", || live.texts("prompt").len() == 2).await;
        live.mark("go");
    });
    assert_eq!(outcome, QueueOutcome::Done);
    wait_for("the session's agy gone", || live.resident().is_none()).await;
    assert_told(&live, &qid, "no sign yet", "synthetic exit");
}

/// A second stop ends an agy that ignores the first, with a message it gave no
/// sign of.
#[tokio::test]
async fn a_forced_stop_with_a_message_on_its_way_is_told_after_it() {
    let bench = Bench::new();
    let marks = [("slow_answer", "60000"), ("ignore_cancel", "1")];
    let live = bench.start_with("wait:go", &marks, &SendOptions::default()).await;
    let qid = live.queue("on its way").await;
    let (outcome, ()) = tokio::join!(live.steer(&qid), async {
        wait_for("agy has the prompt", || live.texts("prompt").len() == 2).await;
        assert!(bench.agy().run().interrupt(&live.id));
        assert!(bench.agy().run().interrupt(&live.id));
    });
    assert_eq!(outcome, QueueOutcome::Done);
    wait_for("the session's agy gone", || live.resident().is_none()).await;
    assert_told(&live, &qid, "on its way", "stopped by force");
}

/// An agy that has closed its input gets no message: it is told as not sent,
/// with the turn that ends for want of a way to reach agy.
#[tokio::test]
async fn a_message_that_cannot_be_written_is_told_as_not_sent() {
    let bench = Bench::new();
    let live = bench.start_with("wait:go", &[("deaf_after", "1")], &SendOptions::default()).await;
    wait_for("agy reads nothing more", || live.log("deaf").len() == 1).await;
    let qid = live.queue("never written").await;
    assert_eq!(live.steer(&qid).await, QueueOutcome::Unreachable);
    wait_for("the session's agy gone", || live.resident().is_none()).await;
    assert_eq!(live.texts("prompt"), ["wait:go"]);
    assert_eq!(live.user_rows("never written"), 0);
    let errors = live.rows_of("error");
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert!(errors[0].contains("exited during the turn"), "{errors:?}");
    assert!(errors[1].contains("1 queued message(s) were not sent"), "{errors:?}");
    assert_eq!(live.receipt(&qid), Some(StoredReceipt::Failed));
    assert_eq!((live.pending(), live.alerts()), (vec![], 1));
}

/// The turn is stopped while a second message waits to be steered behind one
/// agy has given no sign of. It was not meant for the next turn: it waits, and
/// has a turn of its own.
#[tokio::test]
async fn a_message_still_to_be_steered_when_the_turn_ends_is_not_steered_into_the_next() {
    let bench = Bench::new();
    let live = bench.start_with("wait:go", &[("slow_answer", "60000")], &SendOptions::default()).await;
    let next = live.queue("wait:next").await;
    let sent = live.queue("sent").await;
    let behind = live.queue("behind").await;
    let (first, second, ()) = tokio::join!(live.steer(&sent), live.steer(&behind), async {
        wait_for("agy has the first", || live.texts("prompt").len() == 2).await;
        assert!(bench.agy().run().interrupt(&live.id));
    });
    assert_eq!(first, QueueOutcome::Done, "agy may have it");
    let QueueOutcome::Refused { reason } = second else { panic!("{second:?}") };
    assert!(reason.contains("the turn in flight ended"), "{reason}");

    wait_for("the next turn", || live.said().contains("(wait:next)")).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(live.texts("prompt"), ["wait:go", "sent", "wait:next"]);
    let waiting = live.resident().expect("resident").queued_messages;
    assert_eq!(waiting.iter().map(|m| (m.id.as_str(), m.steered)).collect::<Vec<_>>(), [(behind.as_str(), false)]);
    live.mark("next");
    live.until_at_rest().await;
    for (qid, text) in [(&sent, "sent"), (&next, "wait:next"), (&behind, "behind")] {
        live.assert_delivered_once(qid, text);
    }
    assert_eq!(live.rows_of("turn_end"), ["cancelled", "end_turn", "end_turn"]);
    live.close().await;
}

/// agy goes, by itself or by force, with one message on its way and another
/// still to be steered: whoever asked for either is told at once.
#[tokio::test]
async fn whoever_waits_to_steer_is_told_when_agy_is_gone() {
    let bench = Bench::new();
    let of = |forced: bool| {
        let bench = &bench;
        async move {
            let marks = [("slow_answer", "60000"), ("ignore_cancel", "1")];
            let live = bench.start_with("wait:go exit", &marks, &SendOptions::default()).await;
            let sent = live.queue("sent").await;
            let behind = live.queue("behind").await;
            let asked = std::time::Instant::now();
            let (first, second, ()) = tokio::join!(live.steer(&sent), live.steer(&behind), async {
                wait_for("agy has the first", || live.texts("prompt").len() == 2).await;
                if forced {
                    assert!(bench.agy().run().interrupt(&live.id));
                    assert!(bench.agy().run().interrupt(&live.id));
                } else {
                    live.mark("go");
                }
            });
            assert!(asked.elapsed() < Duration::from_secs(4), "not left to wait: {:?}", asked.elapsed());
            assert_eq!(first, QueueOutcome::Done);
            assert!(matches!(second, QueueOutcome::Refused { .. }), "forced {forced}: {second:?}");
            wait_for("the session's agy gone", || live.resident().is_none()).await;
            assert_eq!((live.user_rows("sent"), live.user_rows("behind")), (1, 0), "{:?}", live.rows());
            assert_eq!((live.receipt(&sent), live.receipt(&behind)), (Some(StoredReceipt::Sent), Some(StoredReceipt::Failed)));
            assert_eq!(live.pending(), []);
        }
    };
    tokio::join!(of(false), of(true));
}

/// What the account a session moves to is asked to finish: every request of
/// the turn the limit ended, in order, once.
fn assert_asked_to_complete(prompt: &str, requests: &[&str]) {
    let (_, asked) = prompt
        .split_once("Last user requests to complete, in the order they were sent")
        .unwrap_or_else(|| panic!("no list of requests: {prompt}"));
    let (_, list) = asked.split_once(":\n\n").expect("a list");
    let expected: Vec<String> = requests.iter().enumerate().map(|(at, text)| format!("{}. {text}", at + 1)).collect();
    assert_eq!(list, expected.join("\n\n"));
}

/// A limit reached after messages were steered in: the session moves once, and
/// the other account is asked for all of them. When that one is out of quota
/// too, the next is asked for the same.
#[tokio::test]
async fn a_limit_moves_the_session_with_every_request_of_the_turn() {
    let bench = Bench::new();
    let logins = bench.logins(3).await;
    let opening = "wait:go say:opening";
    let live = bench.start_with(opening, &[], &on_account(&logins[0])).await;
    let first = live.steered("say:first").await;
    let second = live.steered("banner second").await;
    live.mark("go");
    wait_for("the session on its third account", || live.said().contains("went through")).await;
    live.until_at_rest().await;

    let prompts = live.log("prompt");
    let on = |login: &str| -> Vec<&str> {
        prompts
            .iter()
            .filter(|entry| entry["login"].as_str().is_some_and(|dir| dir.contains(login)))
            .filter_map(|entry| entry["text"].as_str())
            .collect()
    };
    assert_eq!(on(&logins[0]), [opening, "say:first", "banner second"]);
    for login in &logins[1..] {
        let asked = on(login);
        assert_eq!(asked.len(), 1, "moved to each account once: {asked:?}");
        assert_asked_to_complete(asked[0], &[opening, "say:first", "banner second"]);
    }
    let moves = live.rows_of("session_switch");
    assert_eq!(moves.len(), 2, "{moves:?}");
    for (qid, text) in [(&first, "say:first"), (&second, "banner second")] {
        live.assert_delivered_once(qid, text);
    }
    assert_eq!(live.alerts(), 1, "one end, on the account that answered");
    live.close().await;
}

/// Without a steered message, the account a session moves to is told what it
/// always was.
#[tokio::test]
async fn a_limit_without_a_steered_message_repeats_the_one_request() {
    let bench = Bench::new();
    let logins = bench.logins(2).await;
    let live = bench.start_with("say:opening banner", &[], &on_account(&logins[0])).await;
    wait_for("the session on its second account", || live.said().contains("went through")).await;
    live.until_at_rest().await;
    let prompts = live.texts("prompt");
    assert_eq!(prompts.len(), 2);
    assert!(prompts[1].ends_with("\n\nLast user request to complete:\nsay:opening banner"), "{}", prompts[1]);
    live.close().await;
}

/// The server stops with a message on its way: the next one says it may have
/// begun, and does not send it again. One agy took is sent, and not reported.
#[test]
fn a_restart_reports_a_message_on_its_way_and_not_one_agy_took() {
    let runtime = || tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("runtime");
    let server = runtime();
    let mut bench = Bench::new();
    let (id, work, taken, on_its_way) = server.block_on(async {
        let live = bench.start("wait:go").await;
        let taken = live.steered("agy took this").await;
        live.mark_with("slow_answer", "60000");
        let on_its_way = live.queue("on its way").await;
        let steering = tokio::time::timeout(Duration::from_millis(700), live.steer(&on_its_way)).await;
        assert!(steering.is_err(), "no sign of it yet");
        assert_eq!(live.pending(), [("on its way".to_owned(), true)]);
        (live.id, live.work, taken, on_its_way)
    });
    server.shutdown_timeout(Duration::from_secs(5));

    let next = runtime();
    next.block_on(async {
        let (_paths, accounts, providers, alerts) = setup_providers(bench.home.path(), Duration::from_secs(5));
        (bench.providers, bench.accounts, bench.alerts) = (providers, accounts, alerts);
        bench.providers.adopt_all().await;
        let live = Live { bench: &bench, id, work };
        let errors = live.rows_of("error");
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("1 message that may have already started"), "{errors:?}");
        assert!(errors[0].contains("on its way") && !errors[0].contains("agy took this"), "{errors:?}");
        assert_eq!(live.receipt(&taken), Some(StoredReceipt::Sent));
        assert_eq!(live.receipt(&on_its_way), Some(StoredReceipt::Failed));
        assert_eq!((live.pending(), live.texts("prompt").len()), (vec![], 3));
    });
    next.shutdown_timeout(Duration::from_secs(5));
}
