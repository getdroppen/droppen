//! A switch that superseded another: nothing said about the earlier one is
//! waited for, so no failure after it is taken to have moved nothing, and the
//! process is not switched back to a mode a superseded switch asked for while
//! that switch's report may still come.

use super::permission_switch_drift_tests::{in_plan, restarted_for_plan};
use super::permission_switch_tests::{answer, in_mode, named, refused, switches, switching};
use super::*;
use crate::resident::permission_switch::{PermissionSwitch, Refusal, Settled, SWITCH_TIMEOUT};

// ------------------------------------------------------------ pure parts

/// Once a switch superseded others, a refusal of it leaves the process adrift
/// even while it still says the mode from before: a superseded switch may have
/// taken, and its report may come after the refusal. However many were
/// superseded, and whether their answers came first or not.
#[test]
fn a_refusal_after_a_superseded_switch_leaves_the_process_adrift() {
    for superseded in [&["acceptEdits"][..], &["acceptEdits", "dontAsk"][..]] {
        for answered_first in [false, true] {
            let case = format!("{superseded:?}, answered first: {answered_first}");
            let mut switch = named(Some("2.1.353"));
            for (n, target) in superseded.iter().enumerate() {
                switch.begin(format!("r{n}"), target, "plan");
            }
            switch.begin("last".to_owned(), "auto", "plan");
            if answered_first {
                for (n, target) in superseded.iter().enumerate() {
                    assert_eq!(switch.answer(&answer(&format!("r{n}"), Some(target)), Some("plan")), None, "{case}");
                }
            }
            assert!(
                matches!(
                    switch.answer(&refused("last", "auto_mode_model"), Some("plan")),
                    Some(Settled::Failed { .. })
                ),
                "{case}"
            );
            assert!(
                switch.is_adrift(),
                "{case}: the process says plan, but a superseded switch may have taken"
            );
            assert_eq!(switch.shown(), Some("plan"), "{case}");
            assert!(!switch.vouches(Some("plan"), Some("plan")), "{case}");
            // The superseded switches' late answers and reports change nothing.
            for (n, target) in superseded.iter().enumerate() {
                assert_eq!(switch.answer(&answer(&format!("r{n}"), Some(target)), Some(target)), None, "{case}");
                assert_eq!(switch.report(target), None, "{case}");
            }
            assert!(switch.is_adrift(), "{case}");
        }
    }
}

/// Every other way a switch that superseded another fails leaves the process
/// adrift too: no answer or no report in time, an answer naming another mode,
/// and the superseded switch's report read after the latest one's answer.
#[test]
fn every_failure_after_a_superseded_switch_leaves_the_process_adrift() {
    type Failure = fn(&mut PermissionSwitch);
    let cases: [(&str, Failure); 4] = [
        ("no answer in time", |switch| {
            switch.timed_out("r2");
        }),
        ("no report in time", |switch| {
            switch.answer(&answer("r2", Some("dontAsk")), Some("plan"));
            switch.timed_out("r2");
        }),
        ("an answer naming another mode", |switch| {
            switch.answer(&answer("r2", Some("acceptEdits")), Some("plan"));
        }),
        ("the superseded switch's report after the answer", |switch| {
            switch.answer(&answer("r2", Some("dontAsk")), Some("plan"));
            switch.report("acceptEdits");
        }),
    ];
    for (case, fail) in cases {
        let mut switch = named(Some("2.1.353"));
        switch.begin("r1".to_owned(), "acceptEdits", "plan");
        switch.begin("r2".to_owned(), "dontAsk", "plan");
        fail(&mut switch);
        assert!(!switch.is_pending(), "{case}: settled");
        assert!(switch.is_adrift(), "{case}");
        assert_eq!(switch.shown(), Some("plan"), "{case}");
    }
}

/// A switch that superseded another still commits on its own answer and the
/// report of its mode after it: the superseded switch's answer, and its report
/// before the latest answer, are not the latest switch's signals.
#[test]
fn a_switch_that_superseded_another_still_commits() {
    let mut switch = named(Some("2.1.353"));
    switch.begin("r1".to_owned(), "acceptEdits", "plan");
    switch.begin("r2".to_owned(), "dontAsk", "plan");
    assert_eq!(switch.answer(&answer("r1", Some("acceptEdits")), Some("plan")), None);
    assert_eq!(switch.report("acceptEdits"), None, "the superseded switch's report, before the answer");
    assert!(switch.is_pending());
    assert_eq!(switch.answer(&answer("r2", Some("dontAsk")), Some("acceptEdits")), None);
    assert_eq!(switch.report("dontAsk"), Some(Settled::Committed("dontAsk".to_owned())));
    assert!(!switch.is_adrift());
    assert!(switch.vouches(Some("dontAsk"), Some("dontAsk")));
}

/// While a switch that superseded others is outstanding, a mode one of them
/// asked for is not asked for again: that switch's report would read as the
/// new one's. The mode from before them may be asked for, and once the switch
/// settles any may.
#[test]
fn a_mode_a_superseded_switch_asked_for_waits_for_the_switch_outstanding() {
    let mut switch = named(Some("2.1.353"));
    switch.begin("r1".to_owned(), "acceptEdits", "plan");
    assert_eq!(switch.refusal(Some("plan"), "dontAsk"), None, "nothing superseded yet");
    switch.begin("r2".to_owned(), "dontAsk", "plan");
    assert_eq!(switch.refusal(Some("plan"), "acceptEdits"), Some(Refusal::AskedBefore));
    assert_eq!(switch.refusal(Some("plan"), "plan"), None, "the mode from before them");
    assert_eq!(switch.answer(&answer("r2", Some("dontAsk")), Some("plan")), None);
    assert_eq!(
        switch.refusal(Some("plan"), "acceptEdits"),
        Some(Refusal::AskedBefore),
        "awaiting the report"
    );
    assert_eq!(switch.report("dontAsk"), Some(Settled::Committed("dontAsk".to_owned())));
    assert_eq!(switch.refusal(Some("dontAsk"), "acceptEdits"), None, "settled");
}

// ------------------------------------------------------------ the driver

/// Shell functions a fake claude answers with: `ok <request> <mode>`,
/// `no <request>` (refused, as `auto` is for a model without it) and
/// `says <mode>` (the report).
const ANSWERING: &str = r#"ok() { printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s","response":{"mode":"%s"}}}\n' "$1" "$2"; }
no() { printf '{"type":"control_response","response":{"subtype":"error","request_id":"%s","error":"auto mode unavailable for this model","error_code":"auto_mode_model"}}\n' "$1"; }
says() { printf '{"type":"system","subtype":"status","status":null,"permissionMode":"%s"}\n' "$1"; }
"#;

/// A message waiting behind switches that superseded one another, the last
/// refused: whatever order the answers and reports come in, the message
/// restarts the process in its own mode rather than run where a superseded
/// switch may have taken it.
#[tokio::test]
async fn a_message_held_for_superseded_switches_restarts_for_its_own_mode() {
    let cases: [(&str, &[&str], &str); 3] = [
        (
            "the superseded switch's report after the refusal",
            &["acceptEdits", "auto"],
            r#"ok "$rid1" "$mode1"; no "$rid2"; says "$mode1""#,
        ),
        (
            "the superseded switch's answer after the refusal",
            &["acceptEdits", "auto"],
            r#"no "$rid2"; ok "$rid1" "$mode1"; says "$mode1""#,
        ),
        (
            "two superseded, both reports after the refusal",
            &["acceptEdits", "dontAsk", "auto"],
            r#"ok "$rid1" "$mode1"; ok "$rid2" "$mode2"; no "$rid3"; says "$mode1"; says "$mode2""#,
        ),
    ];
    for (case, picks, answers) in cases {
        // Every request is read before any is answered, and the answers wait
        // for the message to be queued behind them.
        let on_switch = format!(
            r#"k=$((k + 1)); eval "rid$k=\$rid; mode$k=\$mode"
    if [ "$k" = {} ]; then await_file answer; {answers}; fi"#,
            picks.len()
        );
        let harness = in_plan(&format!("{ANSWERING}k=0\n{}", switching(&on_switch))).await;
        for pick in picks {
            harness.providers().permission_picked(Source::Claude, SESSION, pick);
        }
        until("every request read", || switches(&harness).len() == picks.len()).await;
        harness.send_with("needs plan", harness.recipe(in_mode(Some("plan"))));
        until("held behind the switch", || harness.state().queued == 1).await;
        harness.nudge("answer");
        until(case, || harness.spawns().len() == 1).await;
        until("the message in the replacement", || {
            harness.after().iter().any(|line| line.contains("needs plan"))
        })
        .await;
        assert!(
            !harness.seen().iter().any(|line| line.contains("needs plan")),
            "{case}: never given to the process a superseded switch may have moved: {:?}",
            harness.seen()
        );
    }
}

/// A pick of a mode a superseded switch asked for, while the switch that
/// superseded it is outstanding, asks claude nothing; once that switch gives
/// up, a message wanting the mode from before restarts as it would anyway.
#[tokio::test]
async fn a_pick_back_to_a_superseded_mode_asks_nothing_while_its_report_may_come() {
    // Never answered, so every line is read, and logged, as it comes.
    let harness = in_plan(&switching(":")).await;
    harness.providers().permission_picked(Source::Claude, SESSION, "acceptEdits");
    harness.providers().permission_picked(Source::Claude, SESSION, "dontAsk");
    until("both requests read", || switches(&harness).len() == 2).await;
    harness.providers().permission_picked(Source::Claude, SESSION, "acceptEdits");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(switches(&harness).len(), 2, "{:?}", harness.seen());
    tokio::time::sleep(SWITCH_TIMEOUT).await;
    restarted_for_plan(&harness).await;
}
