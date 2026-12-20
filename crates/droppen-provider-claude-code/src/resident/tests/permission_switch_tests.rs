//! A live process' permission mode switched in place: the allow rules, the
//! two signals a switch waits for, the queue held while it does, and the
//! restart every refused or failed switch falls back to.

use super::*;
use crate::resident::permission_switch::{PermissionSwitch, Refusal, Settled};

// ------------------------------------------------------------ pure parts

/// A switch state for a process that named `version` in its `init`.
pub(super) fn named(version: Option<&str>) -> PermissionSwitch {
    let mut switch = PermissionSwitch::default();
    switch.note_version(version.map(str::to_owned));
    switch
}

pub(super) fn answer(request_id: &str, mode: Option<&str>) -> ControlAnswer {
    ControlAnswer {
        request_id: request_id.to_owned(),
        outcome: ControlOutcome::Success {
            mode: mode.map(str::to_owned),
        },
    }
}

pub(super) fn refused(request_id: &str, code: &str) -> ControlAnswer {
    ControlAnswer {
        request_id: request_id.to_owned(),
        outcome: ControlOutcome::Error {
            code: Some(code.to_owned()),
            message: Some("auto mode unavailable for this model".to_owned()),
        },
    }
}

/// The measured versions are a closed range, read off `claude_code_version`;
/// one outside it, one the process has not named, and anything that is not
/// three plain numbers take the restart.
#[test]
fn only_versions_inside_the_measured_range_switch_in_place() {
    for version in ["2.1.312", "2.1.330", "2.1.353"] {
        assert_eq!(named(Some(version)).refusal(Some("acceptEdits"), "plan"), None, "{version}");
    }
    for version in ["2.1.311", "2.1.354", "2.0.400", "3.1.320", "2.1", "2.1.320.1", "2.1.330-beta", "v2.1.330", ""] {
        assert_eq!(
            named(Some(version)).refusal(Some("acceptEdits"), "plan"),
            Some(Refusal::Version),
            "{version}"
        );
    }
    assert_eq!(named(None).refusal(Some("acceptEdits"), "plan"), Some(Refusal::Version), "never named");
    // An `init` that names no version leaves the last one standing: the
    // process is the same one.
    let mut switch = named(Some("2.1.353"));
    switch.note_version(None);
    assert_eq!(switch.refusal(Some("acceptEdits"), "plan"), None);
}

/// Into `acceptEdits`, `auto`, `plan` and `dontAsk` only; out of every
/// measured mode but `default`; and never `bypassPermissions` to `plan`.
#[test]
fn the_allow_rules_cover_targets_origins_and_bypass_to_plan() {
    let switch = named(Some("2.1.353"));
    for from in ["acceptEdits", "auto", "plan", "dontAsk", "bypassPermissions"] {
        for to in ["acceptEdits", "auto", "plan", "dontAsk"] {
            let expected = (from == "bypassPermissions" && to == "plan").then_some(Refusal::BypassToPlan);
            assert_eq!(switch.refusal(Some(from), to), expected, "{from} -> {to}");
        }
    }
    for to in ["bypassPermissions", "default", "delegate", ""] {
        assert_eq!(switch.refusal(Some("acceptEdits"), to), Some(Refusal::Target), "into {to}");
    }
    for from in ["default", "delegate"] {
        assert_eq!(switch.refusal(Some(from), "plan"), Some(Refusal::Origin), "out of {from}");
    }
    assert_eq!(switch.refusal(None, "plan"), Some(Refusal::Origin), "a process that reported no mode");
}

/// A switch sent while another is outstanding starts from whichever mode wins
/// the first, so both are held to the rules.
#[test]
fn a_switch_behind_an_outstanding_one_is_judged_from_both_modes() {
    let mut switch = named(Some("2.1.353"));
    switch.begin("first".to_owned(), "acceptEdits", "dontAsk");
    assert_eq!(switch.refusal(Some("bypassPermissions"), "plan"), Some(Refusal::BypassToPlan));
    assert_eq!(switch.refusal(Some("bypassPermissions"), "dontAsk"), None);
}

/// `success` with the target and a later report of it commit; either alone
/// does not, and a report before the answer is not the second signal.
#[test]
fn a_switch_commits_only_on_its_answer_and_a_report_after_it() {
    let mut switch = named(Some("2.1.353"));
    switch.begin("r1".to_owned(), "plan", "acceptEdits");
    assert_eq!(switch.report("plan"), None, "a report before the answer decides nothing");
    assert!(switch.is_pending());
    assert_eq!(switch.answer(&answer("r1", Some("plan")), Some("plan")), None, "the answer alone commits nothing");
    assert!(switch.is_pending());
    assert_eq!(switch.report("plan"), Some(Settled::Committed("plan".to_owned())));
    assert!(!switch.is_pending());
    assert_eq!(switch.refusal(Some("plan"), "plan"), None, "a committed target is not marked failed");

    // The answer, and no report in time.
    switch.begin("r2".to_owned(), "dontAsk", "plan");
    assert_eq!(switch.answer(&answer("r2", Some("dontAsk")), Some("plan")), None);
    assert!(matches!(switch.timed_out("r2"), Some(Settled::Failed { target, .. }) if target == "dontAsk"));
    // A report, and no answer in time.
    switch.begin("r3".to_owned(), "auto", "plan");
    assert_eq!(switch.report("auto"), None);
    assert!(matches!(switch.timed_out("r3"), Some(Settled::Failed { target, .. }) if target == "auto"));
}

/// Refused, answered with another mode, or contradicted after the answer:
/// each fails, and the target is not tried on this process again.
#[test]
fn a_refusal_a_wrong_mode_or_a_contradicting_report_fails_the_switch() {
    let mut switch = named(Some("2.1.353"));
    switch.begin("r1".to_owned(), "auto", "acceptEdits");
    match switch.answer(&refused("r1", "auto_mode_model"), Some("acceptEdits")) {
        Some(Settled::Failed { target, why }) => {
            assert_eq!(target, "auto");
            assert!(why.contains("auto_mode_model"), "{why}");
        }
        other => panic!("an error answer fails the switch, got {other:?}"),
    }
    assert_eq!(switch.refusal(Some("acceptEdits"), "auto"), Some(Refusal::FailedBefore));

    switch.begin("r2".to_owned(), "plan", "acceptEdits");
    assert!(
        matches!(switch.answer(&answer("r2", Some("default")), Some("acceptEdits")), Some(Settled::Failed { target, .. }) if target == "plan"),
        "success naming another mode is a failure"
    );
    switch.begin("r3".to_owned(), "dontAsk", "acceptEdits");
    assert!(
        matches!(switch.answer(&answer("r3", None), Some("acceptEdits")), Some(Settled::Failed { .. })),
        "success naming no mode is a failure"
    );

    let mut switch = named(Some("2.1.353"));
    switch.begin("r4".to_owned(), "plan", "acceptEdits");
    assert_eq!(switch.answer(&answer("r4", Some("plan")), Some("acceptEdits")), None);
    assert!(matches!(switch.report("acceptEdits"), Some(Settled::Failed { .. })));
    assert!(!switch.is_pending());
}

/// Only the latest request is read: an answer or a timer for one it replaced
/// settles nothing.
#[test]
fn a_superseded_switch_is_ignored() {
    let mut switch = named(Some("2.1.353"));
    switch.begin("old".to_owned(), "plan", "acceptEdits");
    switch.begin("new".to_owned(), "dontAsk", "plan");
    assert_eq!(switch.pending_target(), Some("dontAsk"));
    assert_eq!(switch.answer(&refused("old", "invalid_mode"), Some("acceptEdits")), None);
    assert_eq!(switch.answer(&answer("old", Some("plan")), Some("acceptEdits")), None);
    assert_eq!(switch.timed_out("old"), None);
    assert_eq!(switch.answer(&answer("interrupt", None), Some("plan")), None, "another request's answer");
    assert!(switch.is_pending());
    assert_eq!(switch.answer(&answer("new", Some("dontAsk")), Some("plan")), None);
    assert_eq!(switch.report("dontAsk"), Some(Settled::Committed("dontAsk".to_owned())));
    assert_eq!(switch.timed_out("new"), None, "a timer after its switch settled");
}

/// The shapes the CLI writes, and the request it is sent.
#[test]
fn the_wire_reads_answers_and_versions_and_writes_the_request() {
    let line = StdinLine::ControlRequest {
        request_id: "mode-1".to_owned(),
        request: ControlRequest::SetPermissionMode { mode: "plan" },
    }
    .line();
    assert_eq!(
        serde_json::from_str::<Value>(&line).expect("json"),
        serde_json::json!({"type":"control_request","request_id":"mode-1","request":{"subtype":"set_permission_mode","mode":"plan"}})
    );
    let ok: Value = serde_json::from_str(r#"{"type":"control_response","response":{"subtype":"success","request_id":"mode-1","response":{"mode":"plan"}}}"#).unwrap();
    assert_eq!(ControlAnswer::parse(&ok), Some(answer("mode-1", Some("plan"))));
    let error: Value = serde_json::from_str(
        r#"{"type":"control_response","response":{"subtype":"error","request_id":"mode-2","error":"auto mode unavailable for this model","error_code":"auto_mode_model"}}"#,
    )
    .unwrap();
    assert_eq!(ControlAnswer::parse(&error), Some(refused("mode-2", "auto_mode_model")));
    let anonymous: Value = serde_json::from_str(r#"{"type":"control_response","response":{"subtype":"success"}}"#).unwrap();
    assert_eq!(ControlAnswer::parse(&anonymous), None);

    let init: Value = serde_json::from_str(r#"{"type":"system","subtype":"init","claude_code_version":" 2.1.353 "}"#).unwrap();
    assert_eq!(init_version(&init).as_deref(), Some("2.1.353"));
    for blank in [r#"{"claude_code_version":""}"#, r#"{"claude_code_version":7}"#, r#"{}"#] {
        assert_eq!(init_version(&serde_json::from_str(blank).unwrap()), None, "{blank}");
    }
}

/// The permission mode alone, and nothing else, is what may be switched.
#[test]
fn fits_but_for_permission_is_the_permission_alone() {
    let live = Fingerprint {
        model: Some("opus".to_owned()),
        permission: Some("acceptEdits".to_owned()),
        uploads: true,
        ..Fingerprint::default()
    };
    let wants = |change: fn(&mut Fingerprint)| {
        let mut fingerprint = Fingerprint {
            model: Some("opus".to_owned()),
            permission: Some("plan".to_owned()),
            ..Fingerprint::default()
        };
        change(&mut fingerprint);
        fingerprint
    };
    assert!(wants(|_| {}).fits_but_for_permission(&live));
    assert!(wants(|f| f.model = None).fits_but_for_permission(&live), "no opinion on the model");
    assert!(!wants(|f| f.model = Some("fable".to_owned())).fits_but_for_permission(&live), "and the model");
    assert!(!wants(|f| f.effort = Some("high".to_owned())).fits_but_for_permission(&live), "and the effort");
    assert!(!wants(|f| f.account = Some("work".to_owned())).fits_but_for_permission(&live), "and the login");
    assert!(!wants(|f| f.permission = None).fits_but_for_permission(&live), "no opinion is no switch");
    assert!(
        !wants(|f| f.permission = Some("acceptEdits".to_owned())).fits_but_for_permission(&live),
        "the same mode is no switch"
    );
    let chat = Fingerprint {
        chat: true,
        ..Fingerprint::default()
    };
    assert!(!wants(|f| f.chat = true).fits_but_for_permission(&chat), "a chat has no mode");
    let defaulted = Fingerprint::default();
    assert!(
        wants(|f| f.model = None).fits_but_for_permission(&defaulted),
        "a process started with no flag differs in the mode alone"
    );
}

/// The recipe a recovery respawns from names the new mode: replaced where the
/// line had one, put in among the settings where it had none.
#[test]
fn with_permission_mode_replaces_or_inserts_the_flag() {
    let recipe = |args: &[&str], permission: Option<&str>| Recipe {
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        env: Env::new(),
        workdir: None,
        fingerprint: Fingerprint {
            permission: permission.map(str::to_owned),
            ..Fingerprint::default()
        },
    };
    let tail = ["--permission-prompt-tool", "stdio", "--add-dir", "/u", "--disallowedTools", "EnterPlanMode"];
    let cases: [(Vec<&str>, Vec<&str>); 4] = [
        (
            [&["--model", "opus", "--permission-mode", "acceptEdits"][..], &tail[..]].concat(),
            [&["--model", "opus", "--permission-mode", "plan"][..], &tail[..]].concat(),
        ),
        (
            [&["--model", "opus", "--effort", "high"][..], &tail[..]].concat(),
            [&["--model", "opus", "--effort", "high", "--permission-mode", "plan"][..], &tail[..]].concat(),
        ),
        (tail.to_vec(), [&["--permission-mode", "plan"][..], &tail[..]].concat()),
        (Vec::new(), vec!["--permission-mode", "plan"]),
    ];
    for (before, after) in cases {
        let permission = before.contains(&"--permission-mode").then_some("acceptEdits");
        let switched = crate::resident::spawn::with_permission_mode(&recipe(&before[..], permission), "plan");
        assert_eq!(switched.args, after, "from {before:?}");
        assert_eq!(switched.fingerprint.permission.as_deref(), Some("plan"));
    }
}

// ------------------------------------------------------------ the driver

/// `set_permission_mode` answered as the measured CLIs answer it: `success`
/// naming the mode, then a `system:status` reporting it.
pub(super) const ANSWERS: &str = r#"printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s","response":{"mode":"%s"}}}\n' "$rid" "$mode"
    printf '{"type":"system","subtype":"status","status":null,"permissionMode":"%s"}\n' "$mode""#;

/// The answer alone, with no report after it.
pub(super) const ANSWER_ONLY: &str = r#"printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s","response":{"mode":"%s"}}}\n' "$rid" "$mode""#;

/// The report alone, with no answer before it.
pub(super) const REPORT_ONLY: &str = r#"printf '{"type":"system","subtype":"status","status":null,"permissionMode":"%s"}\n' "$mode""#;

/// Refused, as `auto` is for a model that has no auto mode.
pub(super) const REFUSES: &str = r#"printf '{"type":"control_response","response":{"subtype":"error","request_id":"%s","error":"auto mode unavailable for this model","error_code":"auto_mode_model"}}\n' "$rid""#;

/// `success` naming a mode other than the one asked for, then a report of
/// the one asked for.
pub(super) const WRONG_MODE: &str = r#"printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s","response":{"mode":"default"}}}\n' "$rid"
    printf '{"type":"system","subtype":"status","status":null,"permissionMode":"%s"}\n' "$mode""#;

/// A fake claude that logs every line, does `on_switch` with `$rid` and
/// `$mode` for each `set_permission_mode`, and runs every message as a turn
/// that ends at once.
pub(super) fn switching(on_switch: &str) -> String {
    switching_with(on_switch, r#"printf '%s\n' '{"type":"assistant","message":{}}'
    printf '%s\n' '{"type":"result","subtype":"success","is_error":false}'"#)
}

pub(super) fn switching_with(on_switch: &str, on_message: &str) -> String {
    format!(
        r#"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$LOG"
  case "$line" in
  *set_permission_mode*)
    rid=$(printf '%s' "$line" | sed 's/.*"request_id":"\([^"]*\)".*/\1/')
    mode=$(printf '%s' "$line" | sed 's/.*"mode":"\([^"]*\)".*/\1/')
    {on_switch} ;;
  *control_request*) : ;;
  *)
    {on_message} ;;
  esac
done
"#
    )
}

/// The model every `init` here names, which is how a test knows the `init`
/// was read: nothing else puts it on the row.
pub(super) const INIT_MODEL: &str = "claude-under-test";

/// The `init` a measured CLI writes, naming `version` (or none) and `mode`.
pub(super) fn init(version: Option<&str>, mode: &str) -> String {
    let version = version.map(|version| format!(r#","claude_code_version":"{version}""#)).unwrap_or_default();
    format!(
        r#"printf '%s\n' '{{"type":"system","subtype":"init","session_id":"{SESSION}","model":"{INIT_MODEL}","permissionMode":"{mode}"{version}}}'"#
    )
}

/// Wait for the `init` to be read: the driver handles its inbox after the
/// line that put the model on the row, so a command sent after this sees it.
pub(super) async fn initialized(harness: &Harness) {
    until("the init", || {
        let state = harness.state();
        state.model.as_deref() == Some(INIT_MODEL) && state.phase == Phase::Idle
    })
    .await;
}

pub(super) fn in_mode(permission: Option<&str>) -> Fingerprint {
    Fingerprint {
        permission: permission.map(str::to_owned),
        ..Fingerprint::default()
    }
}

/// A driver over `body`, its process started in `live`'s mode and saying
/// `handshake` first.
pub(super) async fn switch_harness(handshake: &str, body: &str, adoption: Adoption) -> Harness {
    let harness = Harness::build(
        handshake,
        body,
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        adoption,
    )
    .await;
    initialized(&harness).await;
    harness
}

/// The ordinary case: a 2.1.353 process in `acceptEdits`.
pub(super) async fn measured(body: &str) -> Harness {
    switch_harness(
        &init(Some("2.1.353"), "acceptEdits"),
        body,
        Adoption {
            live: Some(in_mode(Some("acceptEdits"))),
            ..Adoption::default()
        },
    )
    .await
}

pub(super) fn switches(harness: &Harness) -> Vec<String> {
    harness.seen().into_iter().filter(|line| line.contains("set_permission_mode")).collect()
}

pub(super) fn position(seen: &[String], needle: &str) -> usize {
    seen.iter()
        .position(|line| line.contains(needle))
        .unwrap_or_else(|| panic!("{needle} never reached claude: {seen:?}"))
}

/// Every command sent before this has been handled: the driver reads its
/// inbox in order, and a steer of a message that is not there answers at
/// once.
pub(super) async fn handled(harness: &Harness) {
    assert_eq!(harness.steer("no-such-message").await, QueueOutcome::Unknown);
}

/// A pick of an allowed mode switches the process at once, through the
/// provider registry the composer route calls: no restart, and the mode is
/// in force on the row, in the journal and for the next message.
#[tokio::test]
async fn a_picked_mode_is_switched_in_place() {
    let harness = measured(&switching(ANSWERS)).await;
    harness.providers().permission_picked(Source::Claude, SESSION, "plan");
    until("the switch to commit", || harness.state().requested_permission_mode.as_deref() == Some("plan")).await;

    assert_eq!(harness.state().permission_mode.as_deref(), Some("plan"));
    assert_eq!(switches(&harness).len(), 1, "{:?}", harness.seen());
    assert!(switches(&harness)[0].contains(r#""mode":"plan""#));
    assert!(harness.spawns().is_empty(), "no restart: {:?}", harness.spawns());
    assert_eq!(harness.recorded_fingerprint().and_then(|fp| fp.permission).as_deref(), Some("plan"));

    // The next message asking for it fits as it stands.
    harness.send_with("after the switch", harness.recipe(in_mode(Some("plan"))));
    until("the message", || harness.seen().iter().any(|line| line.contains("after the switch"))).await;
    assert_eq!(switches(&harness).len(), 1, "nothing more to switch");
    assert!(harness.spawns().is_empty());
}

/// A message differing in its mode alone is switched for and delivered into
/// the same process; two in a row with different modes each switch once.
#[tokio::test]
async fn queued_messages_switch_for_their_modes_without_a_restart() {
    let harness = measured(&switching(ANSWERS)).await;
    harness.send_with("first in plan", harness.recipe(in_mode(Some("plan"))));
    harness.send_with("then in dontAsk", harness.recipe(in_mode(Some("dontAsk"))));
    until("both messages", || harness.seen().iter().any(|line| line.contains("then in dontAsk"))).await;

    let seen = harness.seen();
    let modes: Vec<usize> = ["\"mode\":\"plan\"", "first in plan", "\"mode\":\"dontAsk\"", "then in dontAsk"]
        .iter()
        .map(|needle| position(&seen, needle))
        .collect();
    assert!(modes.windows(2).all(|pair| pair[0] < pair[1]), "switch, message, switch, message: {seen:?}");
    assert_eq!(switches(&harness).len(), 2);
    assert!(harness.spawns().is_empty(), "no restart: {:?}", harness.spawns());
    until("the second switch on the row", || harness.state().requested_permission_mode.as_deref() == Some("dontAsk")).await;
    assert_eq!(harness.recorded_fingerprint().and_then(|fp| fp.permission).as_deref(), Some("dontAsk"));
}

/// A message arriving while a switch waits for its answer waits with it, and
/// goes in once the switch is confirmed.
#[tokio::test]
async fn a_message_waits_for_the_switch_in_flight() {
    let harness = measured(&switching(&format!("await_file answer\n    {ANSWERS}"))).await;
    harness.providers().permission_picked(Source::Claude, SESSION, "plan");
    until("the switch request", || !switches(&harness).is_empty()).await;
    harness.send("sent while switching");
    handled(&harness).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    let state = harness.state();
    assert_eq!(state.queued, 1, "held in the queue while the switch is outstanding");
    assert_eq!(state.phase, Phase::Idle, "no turn opened for it yet");

    harness.nudge("answer");
    until("the message", || harness.seen().iter().any(|line| line.contains("sent while switching"))).await;
    let seen = harness.seen();
    assert!(position(&seen, "set_permission_mode") < position(&seen, "sent while switching"));
    assert_eq!(harness.state().requested_permission_mode.as_deref(), Some("plan"));
    assert!(harness.spawns().is_empty());
}

/// Two picks in quick succession: only the latest request's answer counts,
/// and the earlier one's — read while the latest is outstanding — changes
/// nothing.
#[tokio::test]
async fn only_the_latest_switch_is_read() {
    let on_switch = format!("n=$((n + 1)); [ \"$n\" = 1 ] && await_file answer\n    {ANSWERS}");
    let harness = measured(&format!("n=0\n{}", switching(&on_switch))).await;
    harness.providers().permission_picked(Source::Claude, SESSION, "plan");
    harness.providers().permission_picked(Source::Claude, SESSION, "dontAsk");
    handled(&harness).await;
    harness.nudge("answer");
    until("both requests answered", || switches(&harness).len() == 2).await;
    until("the latest to commit", || harness.state().requested_permission_mode.as_deref() == Some("dontAsk")).await;
    assert_eq!(harness.state().permission_mode.as_deref(), Some("dontAsk"));
    assert_eq!(harness.recorded_fingerprint().and_then(|fp| fp.permission).as_deref(), Some("dontAsk"));
    assert!(harness.spawns().is_empty());
}

/// A switch the process did not confirm both ways takes the restart: the
/// answer alone, the report alone, an error, or an answer naming another
/// mode.
#[tokio::test]
async fn a_switch_not_confirmed_twice_falls_back_to_a_restart() {
    for (case, on_switch) in [("answer only", ANSWER_ONLY), ("report only", REPORT_ONLY), ("refused", REFUSES), ("wrong mode", WRONG_MODE)] {
        let harness = measured(&switching(on_switch)).await;
        harness.send_with("needs plan", harness.recipe(in_mode(Some("plan"))));
        until(case, || harness.spawns().len() == 1).await;
        until("the message in the replacement", || harness.after().iter().any(|line| line.contains("needs plan"))).await;
        assert_eq!(switches(&harness).len(), 1, "{case}: tried once: {:?}", harness.seen());
        assert!(
            !harness.seen().iter().any(|line| line.contains("needs plan")),
            "{case}: never delivered to the process that did not switch"
        );
    }
}

/// Each rule that refuses sends nothing and restarts: a version outside the
/// range or not named, a target of `bypassPermissions` or `default`, a
/// process in `default`, and `bypassPermissions` to `plan`.
#[tokio::test]
async fn a_refused_switch_restarts_without_asking() {
    let cases = [
        ("below the range", Some("2.1.311"), "acceptEdits", "plan"),
        ("above the range", Some("2.1.354"), "acceptEdits", "plan"),
        ("no version", None, "acceptEdits", "plan"),
        ("into bypass", Some("2.1.353"), "acceptEdits", "bypassPermissions"),
        ("into default", Some("2.1.353"), "acceptEdits", "default"),
        ("out of default", Some("2.1.353"), "default", "plan"),
        ("bypass to plan", Some("2.1.353"), "bypassPermissions", "plan"),
    ];
    for (case, version, from, to) in cases {
        let harness = switch_harness(
            &init(version, from),
            &switching(ANSWERS),
            Adoption {
                live: Some(in_mode(Some(from))),
                ..Adoption::default()
            },
        )
        .await;
        harness.providers().permission_picked(Source::Claude, SESSION, to);
        harness.send_with("restart for it", harness.recipe(in_mode(Some(to))));
        until(case, || harness.spawns().len() == 1).await;
        assert!(switches(&harness).is_empty(), "{case}: nothing asked of the CLI: {:?}", harness.seen());
    }
}

/// Before `system:init` nothing is switched — the version is not known — and
/// the first `init` makes the next switch possible.
#[tokio::test]
async fn nothing_is_switched_before_init() {
    let body = format!(
        "( await_file init\n  {} ) &\n{}",
        init(Some("2.1.353"), "acceptEdits"),
        switching(ANSWERS)
    );
    let harness = Harness::build(
        "",
        &body,
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            live: Some(in_mode(Some("acceptEdits"))),
            ..Adoption::default()
        },
    )
    .await;
    harness.providers().permission_picked(Source::Claude, SESSION, "plan");
    handled(&harness).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(switches(&harness).is_empty(), "{:?}", harness.seen());

    harness.nudge("init");
    initialized(&harness).await;
    harness.providers().permission_picked(Source::Claude, SESSION, "plan");
    until("the switch to commit", || harness.state().requested_permission_mode.as_deref() == Some("plan")).await;
    assert!(harness.spawns().is_empty());
}

/// A server that took the process over does not know its version until the
/// process' next `init` — the journal does not keep it, and the replayed one
/// is not taken — so a switch before then is a restart.
#[tokio::test]
async fn a_taken_over_process_restarts_until_its_next_init() {
    let history = format!(
        "{}\nprintf '%s\\n' '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false}}'\n",
        init(Some("2.1.353"), "acceptEdits")
    );
    let harness = switch_harness(
        &history,
        &switching(ANSWERS),
        Adoption {
            attach: Some(Witness::None),
            live: Some(in_mode(Some("acceptEdits"))),
            ..Adoption::default()
        },
    )
    .await;
    harness.send_with("needs plan", harness.recipe(in_mode(Some("plan"))));
    until("the restart", || harness.spawns().len() == 1).await;
    assert!(switches(&harness).is_empty(), "{:?}", harness.seen());
}

/// The recipe a recovery respawns from is rewritten with the switch: a
/// process that dies after switching to `plan` comes back in `plan`, not in
/// the mode its first command line named.
#[tokio::test]
async fn a_recovery_after_a_switch_starts_in_the_new_mode() {
    let harness = switch_harness(
        &init(Some("2.1.353"), "acceptEdits"),
        &switching_with(ANSWERS, "exit 3"),
        Adoption {
            live: Some(in_mode(Some("acceptEdits"))),
            recipe: Some(in_mode(Some("acceptEdits"))),
            recipe_args: vec!["--permission-mode".to_owned(), "acceptEdits".to_owned()],
            ..Adoption::default()
        },
    )
    .await;
    harness.providers().permission_picked(Source::Claude, SESSION, "plan");
    until("the switch to commit", || harness.state().requested_permission_mode.as_deref() == Some("plan")).await;
    harness.send("dies on this");
    until("the recovery respawn", || harness.spawns().len() == 1).await;
    let spawned = &harness.spawns()[0];
    assert!(spawned.contains("--permission-mode plan"), "{spawned}");
    assert!(!spawned.contains("acceptEdits"), "{spawned}");
    until("the replacement's record", || {
        harness.recorded_fingerprint().and_then(|fp| fp.permission).as_deref() == Some("plan")
    })
    .await;
}

/// A switch picked mid-turn goes in mid-turn and commits without touching the
/// turn; one wanted while background work runs neither waits for that work
/// nor ends it.
#[tokio::test]
async fn a_switch_goes_in_during_a_turn_and_beside_background_work() {
    let on_message = r#"( await_go; rm -f "$GO"
      printf '%s\n' '{"type":"assistant","message":{}}'
      printf '%s\n' '{"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"b1","task_type":"local_bash"}]}'
      printf '%s\n' '{"type":"result","subtype":"success","is_error":false}' ) &"#;
    let harness = measured(&switching_with(ANSWERS, on_message)).await;
    harness.send("a long turn");
    until("the turn", || harness.state().phase == Phase::Working).await;
    harness.providers().permission_picked(Source::Claude, SESSION, "plan");
    until("the switch to commit mid-turn", || harness.state().requested_permission_mode.as_deref() == Some("plan")).await;
    assert_eq!(harness.state().phase, Phase::Working, "the turn goes on");

    harness.release();
    until("the turn to end with a task left running", || {
        let state = harness.state();
        state.phase == Phase::Idle && state.background == 1
    })
    .await;
    harness.send_with("in dontAsk", harness.recipe(in_mode(Some("dontAsk"))));
    until("the switch beside the task", || harness.state().requested_permission_mode.as_deref() == Some("dontAsk")).await;
    until("the message", || harness.seen().iter().any(|line| line.contains("in dontAsk"))).await;
    assert!(!harness.state().awaiting_background, "not parked behind the task");
    assert_eq!(harness.state().background, 1, "the task is still the process'");
    assert!(harness.spawns().is_empty());
}
