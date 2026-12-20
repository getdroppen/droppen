//! "Apply now" ([`Driver::apply_settings`]), and the permission mode and
//! scheduled-task count the row reports about the process it would end.

use super::*;
use droppen_provider::ApplyOutcome;

/// A message that wants `plan` as the composer sends it: the mode in the
/// fingerprint and on the command line it starts a process with.
fn under_plan(harness: &Harness) -> Recipe {
    let mut recipe = harness.recipe(Fingerprint {
        permission: Some("plan".to_string()),
        ..Fingerprint::default()
    });
    recipe.args = vec!["--permission-mode".to_string(), "plan".to_string()];
    recipe
}

/// A CLI that answers every message at once and exits when its stdin closes,
/// as a real one does once it has nothing left to do.
fn answers_and_exits_on_eof() -> &'static str {
    r#"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$LOG"
  case "$line" in
*control_request*) : ;;
*) printf '%s\n' '{"type":"result","subtype":"success","is_error":false}' ;;
  esac
done
"#
}

async fn apply(harness: &Harness) -> ApplyOutcome {
    tokio::time::timeout(Duration::from_secs(10), harness.registry.apply_settings(SESSION))
        .await
        .expect("apply answers in bounded time")
}

fn resident_is_gone(harness: &Harness) -> bool {
    !harness.registry.residents.lock().expect("residents").contains_key(SESSION)
}

/// The everyday case the button exists for: a permission change parked
/// behind background work goes now, to a process started with the new mode.
#[tokio::test]
async fn applying_restarts_for_a_parked_permission_change_under_the_new_mode() {
    let harness = Harness::start_attached(
        &history_with_an_orphan_task(),
        hold_until_released(),
        Duration::from_secs(3600),
        // No watchdog in the test's lifetime: the ceiling must not be what
        // lets the message through.
        Duration::from_secs(3600),
        Duration::from_millis(120),
        Witness::Fresh,
    )
    .await;
    until("the replay to settle", || harness.state().phase == Phase::Idle).await;
    assert_eq!(harness.state().background, 1, "real background work holds the change back");
    assert_eq!(
        harness.state().permission_mode.as_deref(),
        Some("default"),
        "a process started with no --permission-mode runs in the CLI's default"
    );
    assert_eq!(
        harness.state().requested_permission_mode.as_deref(),
        Some("default"),
        "and requested the CLI's default before replacement"
    );

    harness.send_with("now in plan mode", under_plan(&harness));
    until("the change to park", || harness.state().awaiting_background).await;
    assert!(harness.spawns().is_empty());

    assert_eq!(apply(&harness).await, ApplyOutcome::Restarted);
    let spawns = harness.spawns();
    assert_eq!(spawns.len(), 1, "one replacement: {spawns:?}");
    assert!(spawns[0].contains("--permission-mode plan"), "started with the new mode: {spawns:?}");
    until("the parked message to reach it", || {
        harness.after().iter().any(|line| line.contains("now in plan mode"))
    })
    .await;
    assert_eq!(harness.state().permission_mode.as_deref(), Some("plan"), "and the row says so");
    assert_eq!(
        harness.state().requested_permission_mode.as_deref(),
        Some("plan"),
        "requestedPermissionMode follows the replacement process"
    );
    assert!(!harness.state().awaiting_background);
    assert_eq!(
        harness.state().background,
        0,
        "the background work went with the process it was traded for"
    );
}

/// With nothing waiting, the process is retired, and the next message starts
/// one under the mode it carries rather than going to the old one.
#[tokio::test]
async fn applying_retires_an_idle_process_and_the_next_message_starts_under_the_new_mode() {
    let harness = Harness::ordinary_with(answers_and_exits_on_eof()).await;
    harness.send("in the default mode");
    until("the turn", || harness.state().phase == Phase::Idle && harness.seen().len() == 1).await;

    assert_eq!(apply(&harness).await, ApplyOutcome::Retired);
    assert!(resident_is_gone(&harness), "answered once the process has exited");
    assert!(harness.spawns().is_empty(), "nothing is started for nothing");

    harness
        .registry
        .deliver(
            harness.providers.gate(),
            SESSION,
            "the next message",
            Vec::new(),
            Vec::new(),
            under_plan(&harness),
            None,
            Placement::default(),
        )
        .await
        .expect("the next message starts a process");
    until("it to run there", || harness.after().iter().any(|line| line.contains("the next message"))).await;
    let spawns = harness.spawns();
    assert_eq!(spawns.len(), 1, "{spawns:?}");
    assert!(
        spawns[0].contains("--permission-mode plan"),
        "cold-started under the new mode: {spawns:?}"
    );
    let resident = harness.providers.resident_info(Source::Claude, SESSION).expect("a resident again");
    assert_eq!(resident.permission_mode.as_deref(), Some("plan"));
}

/// A process is only replaced from idle: a turn in flight is refused, said
/// why, and left alone.
#[tokio::test]
async fn applying_during_a_turn_is_refused_and_the_turn_goes_on() {
    let harness = Harness::ordinary().await;
    until("the init", || harness.state().phase == Phase::Idle).await;
    harness.send("a long turn");
    until("the turn", || harness.state().phase == Phase::Working).await;

    match apply(&harness).await {
        ApplyOutcome::Refused(why) => assert!(why.contains("turn is running"), "{why}"),
        other => panic!("refused, not {other:?}"),
    }
    assert!(harness.spawns().is_empty(), "nothing restarted");
    assert_eq!(harness.state().phase, Phase::Working, "the turn is untouched");
    harness.release();
    until("the turn's own end", || harness.state().phase == Phase::Idle).await;
    assert_eq!(harness.injection().map(|run| run.state), Some(InjectionRunState::Ok));
    assert!(!resident_is_gone(&harness), "and the process is still the session's");
}

/// A permission prompt waiting for the user is a turn in flight with a card
/// on screen: refused, and the card stays.
#[tokio::test]
async fn applying_while_a_permission_prompt_waits_is_refused_and_the_prompt_stays() {
    let request = r#"{"type":"control_request","request_id":"req-w1","request":{"subtype":"can_use_tool","tool_name":"Write","input":{"file_path":"/etc/hosts","content":"x"},"tool_use_id":"toolu_w1"}}"#;
    let harness = Harness::ordinary_with(&format!(
        r#"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$LOG"
  case "$line" in
*control_request*|*control_response*) : ;;
*) printf '%s\n' '{request}' ;;
  esac
done
"#
    ))
    .await;
    until("the init", || harness.state().phase == Phase::Idle).await;
    harness.send("write it");
    until("the prompt", || harness.state().permission.is_some()).await;

    match apply(&harness).await {
        ApplyOutcome::Refused(why) => assert!(why.contains("permission prompt"), "{why}"),
        other => panic!("refused, not {other:?}"),
    }
    assert_eq!(harness.state().permission.as_deref(), Some("req-w1"), "the card is still open");
    assert!(harness.spawns().is_empty());
    assert!(!resident_is_gone(&harness));
}

/// An apply's retirement is bounded: a process that ignores its stdin closing
/// and `SIGTERM` is killed once the grace runs out, where an idle retirement
/// would time out and leave it running.
#[tokio::test]
async fn an_apply_that_outlasts_sigterm_ends_in_sigkill() {
    let stubborn = r#"
trap '' TERM
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$LOG"
  printf '%s\n' '{"type":"result","subtype":"success","is_error":false}'
done
touch "${GO}.eof"
n=0
while [ "$n" -lt 600 ]; do
  [ -d "$(dirname "$GO")" ] || exit 0
  sleep 0.05
  n=$((n + 1))
done
"#;
    let harness = Harness::build(
        &preamble(),
        stubborn,
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            close_grace: Duration::from_millis(120),
            retire_term_grace: Duration::from_millis(150),
            ..Adoption::default()
        },
    )
    .await;
    harness.send("hello");
    until("the turn", || harness.state().phase == Phase::Idle && harness.seen().len() == 1).await;
    let pid = harness.record().cli_pid as libc::pid_t;

    assert_eq!(apply(&harness).await, ApplyOutcome::Retired);
    assert!(harness.go.with_extension("eof").exists(), "it was asked politely first");
    assert!(resident_is_gone(&harness));
    // SAFETY: signal 0 only asks whether the process exists.
    until("the process to be gone", || unsafe { libc::kill(pid, 0) } != 0).await;
}

/// A message parked for new settings does not outlive a server restart: the
/// journal cannot keep the environment a process needs (it carries an
/// account's token), so the attach fails it out loud rather than parking it
/// again with nothing to start a process from. Apply then finds nothing
/// waiting, and retires — never a restart for a message with no recipe, and
/// never a retirement that drops a queued message.
#[tokio::test]
async fn after_a_restart_a_message_parked_for_new_settings_is_failed_and_applying_retires() {
    let parked = Queued {
        id: "q-plan".to_string(),
        text: "now in plan mode".to_string(),
        images: Vec::new(),
        files: Vec::new(),
        fingerprint: Fingerprint {
            permission: Some("plan".to_string()),
            ..Fingerprint::default()
        },
        steered: false,
        rotation_attempt: 0,
        continuation: None,
    };
    let harness = Harness::build(
        &history_with_an_orphan_task(),
        answers_and_exits_on_eof(),
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            attach: Some(Witness::Fresh),
            queued: vec![parked],
            ..Adoption::default()
        },
    )
    .await;
    until("the replay to settle", || harness.state().phase == Phase::Idle).await;
    assert_eq!(harness.state().background, 1, "the background work is still there");
    assert_eq!(harness.state().queued, 0, "the message did not survive the restart");
    assert!(!harness.state().awaiting_background, "so nothing is parked");

    assert_eq!(apply(&harness).await, ApplyOutcome::Retired);
    assert!(harness.spawns().is_empty(), "no restart for a message nobody can start a process for");
    assert!(resident_is_gone(&harness));
}

/// A session this server holds no process for has nothing to apply: the
/// next message starts one under whatever it carries.
#[tokio::test]
async fn applying_with_no_process_is_not_needed() {
    let harness = Harness::ordinary().await;
    assert_eq!(harness.registry.apply_settings("no-such-session").await, ApplyOutcome::NotNeeded);
}

/// The mode the row reports is the CLI's own word when it gives one, because
/// a process can leave the mode its command line named — approving a plan
/// does — and the command line otherwise.
#[tokio::test]
async fn the_row_reports_the_mode_the_cli_says_it_runs_in() {
    // The start-up `init` names no mode, as an older CLI's does: the
    // command line answers until the CLI says something.
    let handshake = preamble();
    let body = format!(
        r#"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$LOG"
  case "$line" in
*control_request*) : ;;
*) printf '%s\n' '{{"type":"system","subtype":"init","session_id":"{SESSION}","permissionMode":"acceptEdits"}}'
   printf '%s\n' '{{"type":"result","subtype":"success","is_error":false}}' ;;
  esac
done
"#
    );
    let harness = Harness::build(
        &handshake,
        &body,
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            live: Some(Fingerprint {
                permission: Some("plan".to_string()),
                ..Fingerprint::default()
            }),
            ..Adoption::default()
        },
    )
    .await;
    until("the init", || harness.state().phase == Phase::Idle).await;
    assert_eq!(harness.state().permission_mode.as_deref(), Some("plan"), "the command line's mode");
    harness.send("approve the plan");
    until("the turn's init to say the mode moved", || {
        harness.state().permission_mode.as_deref() == Some("acceptEdits")
    })
    .await;
    let info: droppen_sessions::ResidentInfo = harness.state().into();
    assert_eq!(info.permission_mode.as_deref(), Some("acceptEdits"), "on the wire as well");
}

/// Every mode, every source of it: the CLI's report, the command line, the
/// CLI's default, and none at all for a chat.
#[test]
fn the_running_mode_is_the_report_then_the_command_line_then_the_default() {
    for mode in ["acceptEdits", "auto", "plan", "dontAsk", "bypassPermissions"] {
        let started = Fingerprint {
            permission: Some(mode.to_string()),
            ..Fingerprint::default()
        };
        assert_eq!(started.running_permission(None).as_deref(), Some(mode), "the command line's {mode}");
        assert_eq!(
            Fingerprint::default().running_permission(Some(mode)).as_deref(),
            Some(mode),
            "the CLI's report of {mode}"
        );
        assert_eq!(
            started.running_permission(Some("default")).as_deref(),
            Some("default"),
            "the CLI's report outranks the command line's {mode}"
        );
    }
    assert_eq!(
        Fingerprint::default().running_permission(None).as_deref(),
        Some("default"),
        "the CLI's own default"
    );
    let chat = Fingerprint {
        chat: true,
        ..Fingerprint::default()
    };
    assert_eq!(chat.running_permission(Some("default")), None, "a chat has no permission mode");
}

/// What an "apply now" would end is on the row: a scheduled wakeup counts
/// while it is pending, and stops counting when it has passed.
#[tokio::test]
async fn a_scheduled_wakeup_is_counted_on_the_row_until_it_expires() {
    // Backdated so the clamped minute plus the slack ends a few seconds from
    // now: see `schedule_wakeup_blocks_until_expiry_then_starts_grace`.
    let ts = iso8601(SystemTime::now() - Duration::from_secs(87));
    let body = format!(
        r#"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$LOG"
  printf '%s\n' '{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"tool_use","id":"tu-wk","name":"ScheduleWakeup","input":{{"delaySeconds":10}}}}]}}}}'
  printf '%s\n' '{{"type":"user","timestamp":"{ts}","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"tu-wk","content":"scheduled"}}]}}}}'
  printf '%s\n' '{{"type":"result","subtype":"success","is_error":false}}'
done
"#
    );
    let harness = Harness::ordinary_with(&body).await;
    until("the init", || harness.state().phase == Phase::Idle).await;
    assert_eq!(harness.state().scheduled, Some(0), "nothing scheduled yet, and the count says so");
    harness.send("wake up later");
    until("the wakeup to be counted", || harness.state().scheduled == Some(1)).await;
    let info: droppen_sessions::ResidentInfo = harness.state().into();
    assert_eq!(info.scheduled, Some(1));
    until("the count to drop when it passes", || harness.state().scheduled == Some(0)).await;
}

/// A CLI that answers, then ignores its stdin closing and `SIGTERM`, and
/// stays until its test's home is gone: the process a retirement has to kill.
fn ignores_eof_and_sigterm() -> &'static str {
    r#"
trap '' TERM
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$LOG"
  printf '%s\n' '{"type":"result","subtype":"success","is_error":false}'
done
touch "${GO}.eof"
n=0
while [ "$n" -lt 600 ]; do
  [ -d "$(dirname "$GO")" ] || exit 0
  sleep 0.05
  n=$((n + 1))
done
"#
}

/// The `claude` a restart finds, holding every turn until `released` appears
/// beside `$AFTER`: a restarted turn a test can act in the middle of.
fn replacement_holding_its_turn() -> String {
    format!(
        r#"#!/bin/sh
printf '%s\n' "$*" >> "$SPAWNS"
printf '%s\n' '{{"type":"system","subtype":"hook_started"}}'
printf '{{"type":"system","subtype":"init","session_id":"%s"}}\n' '{SESSION}'
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$AFTER"
  case "$line" in
*control_request*) : ;;
*) n=0
   while [ ! -f "${{AFTER%/*}}/released" ] && [ "$n" -lt 400 ]; do sleep 0.025; n=$((n + 1)); done
   printf '%s\n' '{{"type":"result","subtype":"success","is_error":false}}' ;;
  esac
done
"#
    )
}

/// Two clicks on an idle process: one retirement, and both told so — the
/// second whether it is read while the process goes or after it has gone.
#[tokio::test]
async fn applying_twice_to_an_idle_process_retires_it_once_and_answers_both() {
    let harness = Harness::ordinary_with(answers_and_exits_on_eof()).await;
    harness.send("in the default mode");
    until("the turn", || harness.state().phase == Phase::Idle && harness.seen().len() == 1).await;

    let (first, second) = tokio::join!(apply(&harness), apply(&harness));
    assert_eq!((first, second), (ApplyOutcome::Retired, ApplyOutcome::Retired));
    assert!(resident_is_gone(&harness));
    assert!(harness.spawns().is_empty(), "nothing is started for nothing");
}

/// Two clicks on a parked change: one restart, and the second refused while
/// the restarted turn runs — never a second process, and the message runs once.
#[tokio::test]
async fn applying_twice_to_a_parked_change_restarts_once_and_refuses_the_second() {
    let harness = Harness::start_attached(
        &history_with_an_orphan_task(),
        hold_until_released(),
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        Witness::Fresh,
    )
    .await;
    write_claude(&harness.bin, &replacement_holding_its_turn());
    until("the replay to settle", || harness.state().phase == Phase::Idle).await;
    harness.send_with("now in plan mode", under_plan(&harness));
    until("the change to park", || harness.state().awaiting_background).await;

    let (first, second) = tokio::join!(apply(&harness), apply(&harness));
    assert_eq!(first, ApplyOutcome::Restarted);
    match second {
        ApplyOutcome::Refused(why) => assert!(why.contains("turn is running"), "{why}"),
        other => panic!("the second click is refused while the restarted turn runs, not {other:?}"),
    }
    assert_eq!(harness.spawns().len(), 1, "one replacement: {:?}", harness.spawns());

    std::fs::write(harness.go.with_file_name("released"), "").expect("release the turn");
    until("the restarted turn to end", || harness.state().phase == Phase::Idle).await;
    let ran = harness.after().iter().filter(|line| line.contains("now in plan mode")).count();
    assert_eq!(ran, 1, "the message ran once: {:?}", harness.after());
}

/// A message sent while an apply is retiring the process waits for it to go,
/// then starts a process of its own under the settings it carries.
#[tokio::test]
async fn a_message_sent_while_applying_waits_for_the_process_and_starts_under_its_settings() {
    let lingers = r#"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$LOG"
  case "$line" in
*control_request*) : ;;
*) printf '%s\n' '{"type":"result","subtype":"success","is_error":false}' ;;
  esac
done
touch "${GO}.eof"
n=0
while [ ! -f "${GO}.leave" ] && [ "$n" -lt 400 ]; do
  [ -d "$(dirname "$GO")" ] || exit 0
  sleep 0.025
  n=$((n + 1))
done
"#;
    let harness = Harness::ordinary_with(lingers).await;
    harness.send("in the default mode");
    until("the turn", || harness.state().phase == Phase::Idle && harness.seen().len() == 1).await;

    let applying = apply(&harness);
    let sending = async {
        until("the retirement to close stdin", || harness.go.with_extension("eof").exists()).await;
        let sent = harness.registry.deliver(
            harness.providers.gate(),
            SESSION,
            "sent while applying",
            Vec::new(),
            Vec::new(),
            under_plan(&harness),
            None,
            Placement::default(),
        );
        let leave = async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert!(harness.spawns().is_empty(), "nothing starts while the old process is still going");
            std::fs::write(harness.go.with_extension("leave"), "").expect("let the process go");
        };
        tokio::join!(sent, leave).0
    };
    let (applied, sent) = tokio::join!(applying, sending);
    assert_eq!(applied, ApplyOutcome::Retired);
    sent.expect("the message starts a process of its own");
    until("it to run there", || {
        harness.after().iter().any(|line| line.contains("sent while applying"))
    })
    .await;
    let spawns = harness.spawns();
    assert_eq!(spawns.len(), 1, "{spawns:?}");
    assert!(spawns[0].contains("--permission-mode plan"), "under the settings it carries: {spawns:?}");
}

/// An idle retirement that `SIGTERM` did not end is one an apply finishes:
/// the process is killed, and the apply says it is gone, where on its own the
/// retirement would have timed out and left it running.
#[tokio::test]
async fn applying_during_an_idle_retirement_that_sigterm_did_not_end_kills_the_process() {
    let harness = Harness::build(
        &preamble(),
        ignores_eof_and_sigterm(),
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            resident_idle: Some(Duration::from_millis(150)),
            close_grace: Duration::from_millis(120),
            retire_term_grace: Duration::from_millis(150),
            ..Adoption::default()
        },
    )
    .await;
    harness.send("hello");
    until("the turn", || harness.state().phase == Phase::Idle && harness.seen().len() == 1).await;
    let pid = harness.record().cli_pid as libc::pid_t;
    until("the idle retirement to close stdin", || harness.go.with_extension("eof").exists()).await;
    // A message parked behind the retirement is failed when it times out:
    // the moment `SIGTERM` has had its grace.
    let parked = harness.post_at(
        Pending::new("behind the retirement", harness.recipe(Fingerprint::default())),
        Placement::default(),
    );
    match tokio::time::timeout(Duration::from_secs(5), parked)
        .await
        .expect("bounded")
        .expect("answered")
    {
        LandOutcome::Rejected(why) => assert!(why.contains("SIGTERM"), "{why}"),
        LandOutcome::Landed(_) => panic!("a retirement that timed out takes no message"),
    }

    assert_eq!(apply(&harness).await, ApplyOutcome::Retired);
    assert!(resident_is_gone(&harness));
    // SAFETY: signal 0 only asks whether the process exists.
    until("the process to be gone", || unsafe { libc::kill(pid, 0) } != 0).await;
}

/// An archive asked for while an apply retires the process is refused, not
/// allowed to take the retirement over: that would cancel the `SIGKILL` the
/// apply is owed, and skip the checks an archive makes. The apply still ends
/// the process, and the session is not archived.
#[tokio::test]
async fn archiving_while_settings_apply_is_refused_and_the_process_is_still_killed() {
    let harness = Harness::build(
        &preamble(),
        ignores_eof_and_sigterm(),
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            close_grace: Duration::from_millis(400),
            retire_term_grace: Duration::from_millis(150),
            ..Adoption::default()
        },
    )
    .await;
    harness.send("hello");
    until("the turn", || harness.state().phase == Phase::Idle && harness.seen().len() == 1).await;
    let pid = harness.record().cli_pid as libc::pid_t;

    let applying = apply(&harness);
    let archiving = async {
        until("the apply's retirement to close stdin", || harness.go.with_extension("eof").exists()).await;
        harness.providers.archive(Source::Claude, SESSION).await
    };
    let (applied, archived) = tokio::join!(applying, archiving);
    let refusal = archived.expect_err("the archive is refused while settings apply");
    assert!(refusal.contains("apply new settings"), "{refusal}");
    assert_eq!(applied, ApplyOutcome::Retired, "the apply still ends the process");
    assert!(resident_is_gone(&harness));
    // SAFETY: signal 0 only asks whether the process exists.
    until("the process to be gone", || unsafe { libc::kill(pid, 0) } != 0).await;
    assert!(!crate::sessions::claude::archive::is_claude_archived(
        &harness.registry.host.paths,
        SESSION
    ));
}

/// A wakeup that passes while a background task runs stops being counted
/// then, not when the task ends: the row must not offer to end scheduled
/// work that has already run out.
#[tokio::test]
async fn a_scheduled_wakeup_stops_being_counted_while_background_work_runs() {
    let ts = iso8601(SystemTime::now() - Duration::from_secs(87));
    let body = format!(
        r#"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$LOG"
  printf '%s\n' '{{"type":"system","subtype":"task_started","task_id":"mon-1","task_type":"monitor","description":"watch deploy"}}'
  printf '%s\n' '{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"tool_use","id":"tu-wk","name":"ScheduleWakeup","input":{{"delaySeconds":10}}}}]}}}}'
  printf '%s\n' '{{"type":"user","timestamp":"{ts}","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"tu-wk","content":"scheduled"}}]}}}}'
  printf '%s\n' '{{"type":"result","subtype":"success","is_error":false}}'
done
"#
    );
    let harness = Harness::ordinary_with(&body).await;
    until("the init", || harness.state().phase == Phase::Idle).await;
    harness.send("watch, and wake up later");
    until("the task and the wakeup", || {
        harness.state().background == 1 && harness.state().scheduled == Some(1)
    })
    .await;
    until("the wakeup to stop counting while the task runs", || harness.state().scheduled == Some(0)).await;
    assert_eq!(harness.state().background, 1, "the task is still running");
}

/// A session found archived at boot is being retired for the archive, and an
/// apply then is refused as one during an archive is — at once, not after
/// joining a retirement it has no part in.
#[tokio::test]
async fn applying_while_an_archived_session_is_retired_at_boot_is_refused_as_archived() {
    let idle_history = format!(
        "{}\nprintf '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"done\"}}\\n'",
        preamble()
    );
    let harness = Harness::build(
        &idle_history,
        ignores_eof_and_sigterm(),
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            attach: Some(Witness::None),
            close_grace: Duration::from_secs(3600),
            archived: true,
            ..Adoption::default()
        },
    )
    .await;
    until("the boot retirement to close stdin", || harness.go.with_extension("eof").exists()).await;

    match apply(&harness).await {
        ApplyOutcome::Refused(why) => assert!(why.contains("being archived"), "{why}"),
        other => panic!("refused as archived, not {other:?}"),
    }
    assert!(!resident_is_gone(&harness), "the archive's retirement goes on as it was");
}

/// A restart for a parked change stops the outgoing process the way a
/// retirement does — `SIGTERM` before any `SIGKILL` — which is what lets
/// claude end a background task it started in a session of its own: one a
/// kill of its process group never reaches, and that would run on, adopted
/// by init. The fake ends its task on `SIGTERM`, as claude does.
#[tokio::test]
async fn restarting_for_a_parked_change_lets_claude_end_background_work_in_its_own_session() {
    let body = r#"
perl -MPOSIX -e 'POSIX::setsid() or die; exec @ARGV' sh -c 'n=0; while [ "$n" -lt 1200 ] && [ -d "$1" ]; do sleep 0.05; n=$((n + 1)); done' task "$(dirname "$GO")" &
task=$!
printf '%s\n' "$task" > "${GO}.task"
trap 'kill "$task" 2>/dev/null; wait "$task"; exit 0' TERM
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$LOG"
  case "$line" in
*control_request*) : ;;
*) printf '%s\n' '{"type":"result","subtype":"success","is_error":false}' ;;
  esac
done
n=0
while [ "$n" -lt 1200 ]; do
  [ -d "$(dirname "$GO")" ] || exit 0
  sleep 0.05
  n=$((n + 1))
done
"#;
    let harness = Harness::build(
        &history_with_an_orphan_task(),
        body,
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            attach: Some(Witness::Fresh),
            close_grace: Duration::from_millis(150),
            retire_term_grace: Duration::from_millis(150),
            ..Adoption::default()
        },
    )
    .await;
    until("the replay to settle", || harness.state().phase == Phase::Idle).await;
    let marker = harness.go.with_extension("task");
    until("the task in its own session to start", || marker.exists()).await;
    let task: libc::pid_t = std::fs::read_to_string(&marker).expect("task pid").trim().parse().expect("a pid");
    harness.send_with("now in plan mode", under_plan(&harness));
    until("the change to park", || harness.state().awaiting_background).await;

    let restarted = tokio::time::timeout(Duration::from_secs(30), harness.registry.apply_settings(SESSION))
        .await
        .expect("apply answers in bounded time");
    assert_eq!(restarted, ApplyOutcome::Restarted);
    assert!(harness.spawns()[0].contains("--permission-mode plan"), "{:?}", harness.spawns());
    // SAFETY: signal 0 only asks whether the process exists.
    until("the task in its own session to be gone", || unsafe { libc::kill(task, 0) } != 0).await;
}
