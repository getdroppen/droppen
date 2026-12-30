//! A process this server took over from another, which may have switched it
//! in place — and left it adrift, or died before writing the switch down —
//! without the journal saying so: `live` is the journal's, and the process'
//! own word is trusted only where the two agree, and only once it has been
//! heard.

use super::permission_switch_tests::{in_mode, init, named, switch_harness, switches, switching, ANSWERS, INIT_MODEL};
use super::*;
use crate::resident::permission_switch::{PermissionSwitch, Refusal};

// ------------------------------------------------------------ pure parts

/// A process this driver never switched is vouched for while it reports the
/// mode `live` names, `default` for a `live` of `auto` — the CLI's own
/// downgrade at launch — or nothing, or while nothing names a mode for it.
/// Any other word may be a switch an earlier server made, and is not.
#[test]
fn an_untouched_process_is_vouched_for_only_while_it_reports_live_s_mode() {
    let switch = PermissionSwitch::default();
    for (reported, live) in [
        (Some("plan"), Some("plan")),
        (Some("default"), Some("auto")),
        (None, Some("plan")),
        (Some("acceptEdits"), None),
        (None, None),
    ] {
        assert!(switch.vouches(reported, live), "{reported:?} under {live:?}");
    }
    for (reported, live) in [
        (Some("acceptEdits"), Some("plan")),
        (Some("auto"), Some("plan")),
        (Some("dontAsk"), Some("plan")),
        (Some("bypassPermissions"), Some("acceptEdits")),
        (Some("default"), Some("plan")),
        (Some("auto"), Some("default")),
    ] {
        assert!(!switch.vouches(reported, live), "{reported:?} under {live:?}");
    }
}

/// Lost output leaves the process' word untaken, and nothing switched on it,
/// until it reports again — a repeat of the word before included. A switch
/// outstanding is left to its own timer, and an adrift process stays adrift.
#[test]
fn lost_output_is_not_vouched_for_until_the_process_reports_again() {
    let mut switch = named(Some("2.1.353"));
    switch.lost_output();
    assert!(!switch.vouches(Some("plan"), Some("plan")));
    assert!(!switch.vouches(None, Some("plan")));
    assert_eq!(switch.refusal(Some("plan"), "acceptEdits"), Some(Refusal::Unheard));
    switch.heard();
    assert!(switch.vouches(Some("plan"), Some("plan")));
    assert_eq!(switch.refusal(Some("plan"), "acceptEdits"), None);

    switch.begin("r1".to_owned(), "acceptEdits", "plan");
    switch.lost_output();
    assert!(switch.is_pending(), "left to its timer");
    assert!(switch.timed_out("r1").is_some());
    switch.lost_output();
    switch.heard();
    assert!(switch.is_adrift(), "an adrift process stays adrift");
}

// ------------------------------------------------------------ the driver

/// The lines below, as a fake claude writes them for the shim to replay.
const RESULT: &str = r#"{"type":"result","subtype":"success","is_error":false}"#;

fn answered(request: &str, mode: &str) -> String {
    format!(r#"{{"type":"control_response","response":{{"subtype":"success","request_id":"{request}","response":{{"mode":"{mode}"}}}}}}"#)
}

fn refusal(request: &str) -> String {
    format!(
        r#"{{"type":"control_response","response":{{"subtype":"error","request_id":"{request}","error":"auto mode unavailable for this model","error_code":"auto_mode_model"}}}}"#
    )
}

fn reports(mode: &str) -> String {
    format!(r#"{{"type":"system","subtype":"status","status":null,"permissionMode":"{mode}"}}"#)
}

/// `init` in `plan` from a measured CLI, then `lines`: the history a process
/// started in `plan` leaves for the server that takes it over.
fn started_in_plan(lines: &[String]) -> String {
    std::iter::once(init(Some("2.1.353"), "plan"))
        .chain(lines.iter().map(|line| format!("printf '%s\\n' '{line}'")))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The histories of a process an earlier server switched out of the `plan`
/// its journal names: left adrift by a superseded switch that took, and
/// switched with both signals read by a server that died before writing it
/// down.
fn switched_out_of_plan() -> [(&'static str, String); 2] {
    [
        (
            "left adrift",
            started_in_plan(&[
                RESULT.to_owned(),
                answered("mode-1", "acceptEdits"),
                reports("acceptEdits"),
                refusal("mode-2"),
            ]),
        ),
        (
            "switched, not written down",
            started_in_plan(&[answered("mode-1", "acceptEdits"), reports("acceptEdits")]),
        ),
    ]
}

/// A recipe for `plan`, with the flag a respawn's command line carries.
fn plan_recipe(harness: &Harness) -> Recipe {
    Recipe {
        args: vec!["--permission-mode".to_owned(), "plan".to_owned()],
        ..harness.recipe(in_mode(Some("plan")))
    }
}

/// A process the last server switched out of the mode its journal names
/// reports, when read back, the mode it is in. A message wanting the
/// journal's mode restarts it in exactly that mode rather than run where it
/// is. Until then the row says the mode it runs in, never the journal's as in
/// force, and names no mode as asked for: a client reads the journal's there
/// as the CLI's own downgrade, which a restart cannot cure, and offers none.
/// The replacement, started in the journal's mode, names it again.
#[tokio::test]
async fn a_process_taken_over_in_another_mode_restarts_for_the_journal_s() {
    for (case, history) in switched_out_of_plan() {
        let harness = switch_harness(
            &history,
            &switching(ANSWERS),
            Adoption {
                attach: Some(Witness::None),
                live: Some(in_mode(Some("plan"))),
                ..Adoption::default()
            },
        )
        .await;
        let state = harness.state();
        assert_eq!(state.permission_mode.as_deref(), Some("acceptEdits"), "{case}: the mode it runs in");
        assert_eq!(state.requested_permission_mode, None, "{case}: no mode named as asked for");
        let info: droppen_sessions::ResidentInfo = state.into();
        let wire = serde_json::to_value(&info).expect("serialize ResidentInfo");
        assert_eq!(wire["permissionMode"], "acceptEdits", "{case}");
        assert!(wire.get("requestedPermissionMode").is_none(), "{case}: {wire}");

        harness.send_with("needs plan", plan_recipe(&harness));
        until(case, || harness.spawns().len() == 1).await;
        let spawned = &harness.spawns()[0];
        assert!(spawned.contains("--permission-mode plan"), "{case}: {spawned}");
        until("the message in the replacement", || {
            harness.after().iter().any(|line| line.contains("needs plan"))
        })
        .await;
        until("the replacement named as asked for plan", || {
            let state = harness.state();
            state.permission_mode.as_deref() == Some("plan") && state.requested_permission_mode.as_deref() == Some("plan")
        })
        .await;
        assert!(
            !harness.seen().iter().any(|line| line.contains("needs plan")),
            "{case}: never given to the process in acceptEdits: {:?}",
            harness.seen()
        );
        assert!(switches(&harness).is_empty(), "{case}: nothing switched in place: {:?}", harness.seen());
    }
}

/// A message the last server queued for the journal's mode, inherited with no
/// environment to restart from, is failed and says why rather than run in the
/// mode the process reports.
#[tokio::test]
async fn an_inherited_message_is_not_run_in_another_mode_than_it_was_queued_for() {
    for (case, history) in switched_out_of_plan() {
        let harness = switch_harness(
            &history,
            &switching(ANSWERS),
            Adoption {
                attach: Some(Witness::None),
                live: Some(in_mode(Some("plan"))),
                queued: vec![Queued {
                    id: "q-plan".to_owned(),
                    text: "queued in plan".to_owned(),
                    images: Vec::new(),
                    files: Vec::new(),
                    fingerprint: in_mode(Some("plan")),
                    steered: false,
                    rotation_attempt: 0,
                    continuation: None,
                    inherited_permission: false,
                }],
                ..Adoption::default()
            },
        )
        .await;
        until(case, || harness.injection().is_some_and(|run| run.state == InjectionRunState::Failed)).await;
        let error = harness.injection().expect("a run").error.0.expect("a reason");
        assert!(error.contains("plan, while this process reports acceptEdits"), "{case}: {error}");
        assert!(
            !harness.seen().iter().any(|line| line.contains("queued in plan")),
            "{case}: {:?}",
            harness.seen()
        );
    }
}

/// A switch's answer read back after the last turn ended is not a turn still
/// going: the process taken over is idle, and a message that fits it goes in.
#[tokio::test]
async fn a_switch_answered_after_the_last_turn_reopens_nothing() {
    let history = started_in_plan(&[RESULT.to_owned(), answered("mode-1", "dontAsk"), reports("dontAsk")]);
    let harness = switch_harness(
        &history,
        &switching(ANSWERS),
        Adoption {
            attach: Some(Witness::None),
            live: Some(in_mode(Some("dontAsk"))),
            ..Adoption::default()
        },
    )
    .await;
    assert_eq!(harness.state().phase, Phase::Idle);
    harness.send_with("in dontAsk", harness.recipe(in_mode(Some("dontAsk"))));
    until("the message", || harness.seen().iter().any(|line| line.contains("in dontAsk"))).await;
    assert!(harness.spawns().is_empty());
}

/// History lost to the shim's ring may have held the process' latest word on
/// its mode: until the process says it again, a message wanting a mode
/// restarts it. Once it has said it, its word stands.
#[tokio::test]
async fn a_process_whose_history_lost_its_mode_is_trusted_once_it_says_it_again() {
    // Filler the CLI writes while idle, which the ring keeps in place of the
    // lines before it.
    let filler =
        vec![r#"{"type":"system","subtype":"hook_progress","note":"filler to push the start of the history out of the ring"}"#.to_owned(); 12];
    let lost = [init(Some("2.1.353"), "plan"), format!("printf '%s\\n' '{}'", reports("acceptEdits"))].join("\n");
    let tail = |lines: &[String]| lines.iter().map(|line| format!("printf '%s\\n' '{line}'")).collect::<Vec<_>>().join("\n");
    let cases = [
        ("not heard since", format!("{lost}\n{}", tail(&filler)), true),
        (
            "heard again",
            format!("{lost}\n{}", tail(&[filler.clone(), vec![reports("plan")]].concat())),
            false,
        ),
    ];
    for (case, history, restarts) in cases {
        let harness = Harness::build(
            &history,
            &switching(ANSWERS),
            Duration::from_secs(3600),
            Duration::from_secs(3600),
            Duration::from_millis(120),
            NEVER_SETTLES,
            Adoption {
                attach: Some(Witness::None),
                live: Some(in_mode(Some("plan"))),
                ring: Some(1024),
                // A transcript that ends between turns, so the gap does not
                // leave a turn open in front of the message.
                transcript: Some(
                    r#"{"type":"user","message":{"role":"user","content":"hi"}}
{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"done"}]}}"#
                        .to_owned(),
                ),
                ..Adoption::default()
            },
        )
        .await;
        until("the replay", || harness.state().phase == Phase::Idle).await;
        assert_ne!(harness.state().model.as_deref(), Some(INIT_MODEL), "{case}: the init was lost");
        harness.send_with("needs plan", plan_recipe(&harness));
        if restarts {
            until(case, || harness.spawns().len() == 1).await;
            until("the message in the replacement", || {
                harness.after().iter().any(|line| line.contains("needs plan"))
            })
            .await;
            assert!(
                !harness.seen().iter().any(|line| line.contains("needs plan")),
                "{case}: {:?}",
                harness.seen()
            );
        } else {
            until(case, || harness.seen().iter().any(|line| line.contains("needs plan"))).await;
            assert!(harness.spawns().is_empty(), "{case}");
        }
    }
}
