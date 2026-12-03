//! Unit and harness tests for Claude Code exit-after-turn graceful retirement,
//! exception tracking (background tasks, CronCreate/ScheduleWakeup, non-MCP
//! children), archive alignment, ghost `turn_at` replay fix, and boot adoption
//! of archived residents.

use super::*;

fn log_lines(harness: &Harness) -> Vec<String> {
    std::fs::read_to_string(&harness.log)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

fn instant_reply_and_track_eof() -> &'static str {
    r#"
while IFS= read -r line; do
    printf '%s\n' "$line" >> "$LOG"
    printf '{"type":"result","subtype":"success","is_error":false,"result":"ok"}\n'
done
touch "${GO}.eof"
"#
}

#[test]
fn parse_resident_idle_handles_default_disable_and_overrides() {
    assert_eq!(parse_resident_idle(None), Some(DEFAULT_RESIDENT_IDLE));
    assert_eq!(parse_resident_idle(Some("")), Some(DEFAULT_RESIDENT_IDLE));
    assert_eq!(parse_resident_idle(Some("not-a-number")), Some(DEFAULT_RESIDENT_IDLE));
    assert_eq!(parse_resident_idle(Some("0")), None);
    assert_eq!(parse_resident_idle(Some(" 0 ")), None);
    assert_eq!(parse_resident_idle(Some("250")), Some(Duration::from_millis(250)));
    assert_eq!(parse_resident_idle(Some(" 60000 ")), Some(Duration::from_secs(60)));
}

#[tokio::test]
async fn idle_resident_retires_via_stdin_eof_after_grace_period() {
    let harness = Harness::build(
        &preamble(),
        instant_reply_and_track_eof(),
        Duration::from_secs(3600),
        // Huge watchdog tick proves the independent select! deadline drives idle exit.
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            resident_idle: Some(Duration::from_millis(250)),
            ..Adoption::default()
        },
    )
    .await;

    harness.send("hello");
    until("first turn to finish", || {
        harness.state().phase == Phase::Idle && log_lines(&harness).len() == 1
    })
    .await;

    // Resident retires cleanly via stdin EOF after the 250 ms grace period.
    until("idle resident to retire", || {
        !harness.registry.residents.lock().unwrap().contains_key(SESSION)
    })
    .await;
    let eof_marker = harness.go.with_extension("eof");
    until("fake claude to observe stdin EOF", || eof_marker.exists()).await;
    assert!(
        harness.registry.host.journal.read().iter().all(|r| r.session_id != SESSION),
        "journal entry must be removed after clean idle retirement"
    );
    assert!(
        harness.injection().is_none_or(|inj| inj.state != InjectionRunState::Failed),
        "idle retirement must never mark a turn Failed: {:?}",
        harness.injection()
    );
}

#[tokio::test]
async fn message_within_grace_reuses_warm_resident_and_resets_clock() {
    let harness = Harness::build(
        &preamble(),
        instant_reply_and_track_eof(),
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            resident_idle: Some(Duration::from_millis(500)),
            ..Adoption::default()
        },
    )
    .await;

    harness.send("turn one");
    until("turn one to settle", || {
        harness.state().phase == Phase::Idle && log_lines(&harness).len() == 1
    })
    .await;

    // Arrive inside the 500 ms grace period: must reuse the same live process.
    tokio::time::sleep(Duration::from_millis(180)).await;
    assert!(
        harness.registry.residents.lock().unwrap().contains_key(SESSION),
        "resident must still be warm during grace period"
    );
    harness.send("turn two");
    until("turn two to settle on same resident", || {
        harness.state().phase == Phase::Idle && log_lines(&harness).len() == 2
    })
    .await;
    assert!(
        std::fs::read_to_string(&harness.spawns).unwrap_or_default().is_empty(),
        "warm reuse must not spawn a replacement process"
    );

    // After turn two finishes, a fresh grace period runs and then retires cleanly.
    tokio::time::sleep(Duration::from_millis(180)).await;
    assert!(
        harness.registry.residents.lock().unwrap().contains_key(SESSION),
        "grace clock must restart from zero after turn two"
    );
    until("resident to retire after second turn's grace", || {
        !harness.registry.residents.lock().unwrap().contains_key(SESSION)
    })
    .await;
}

#[tokio::test]
async fn retire_escalates_from_stdin_eof_to_sigterm() {
    let body = r#"
trap 'touch "${GO}.sigterm"; exit 0' TERM
while IFS= read -r line; do
    printf '%s\n' "$line" >> "$LOG"
    printf '{"type":"result","subtype":"success","is_error":false,"result":"ok"}\n'
done
# Ignore stdin EOF and stay alive until SIGTERM arrives.
touch "${GO}.saw_eof"
while true; do
    sleep 0.05
done
"#;
    let harness = Harness::build(
        &preamble(),
        body,
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            resident_idle: Some(Duration::from_millis(150)),
            close_grace: Duration::from_millis(200),
            ..Adoption::default()
        },
    )
    .await;

    harness.send("hello");
    until("turn to finish", || harness.state().phase == Phase::Idle && log_lines(&harness).len() == 1).await;

    let saw_eof = harness.go.with_extension("saw_eof");
    let sigterm = harness.go.with_extension("sigterm");
    until("stdin EOF observed", || saw_eof.exists()).await;
    until("SIGTERM escalation observed", || sigterm.exists()).await;
    until("resident to finish after SIGTERM", || {
        !harness.registry.residents.lock().unwrap().contains_key(SESSION)
    })
    .await;
}

#[tokio::test]
async fn monitor_background_task_blocks_idle_exit_until_finished() {
    let body = format!(
        r#"
if IFS= read -r line; then
    printf '%s\n' "$line" >> "$LOG"
    printf '{{"type":"system","subtype":"task_started","task_id":"mon-1","task_type":"monitor","description":"watch deploy"}}\n'
    printf '{{"type":"result","subtype":"success","is_error":false,"result":"watching"}}\n'
fi
while [ ! -f "${{GO%/*}}/done" ]; do sleep 0.05; done
printf '{{"type":"system","subtype":"task_notification","task_id":"mon-1","status":"completed"}}\n'
while IFS= read -r line; do
    printf '%s\n' "$line" >> "$LOG"
done
"#
    );
    let harness = Harness::build(
        &preamble(),
        &body,
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            resident_idle: Some(Duration::from_millis(200)),
            ..Adoption::default()
        },
    )
    .await;

    harness.send("start monitor");
    until("turn finished with active monitor task", || {
        harness.state().phase == Phase::Idle && harness.state().background == 1
    })
    .await;

    // Must stay alive past 2x the idle grace while Monitor task is running.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        harness.registry.residents.lock().unwrap().contains_key(SESSION),
        "resident must not retire while a Monitor background task is active"
    );

    // Finish the background task; resident should now retire after the grace period.
    harness.nudge("done");
    until("background task cleared", || harness.state().background == 0).await;
    until("resident to retire after background task ends", || {
        !harness.registry.residents.lock().unwrap().contains_key(SESSION)
    })
    .await;
}

#[tokio::test]
async fn cron_create_blocks_idle_exit_until_cron_delete_and_survives_replay() {
    // Live path: turn 1 creates cron-1; stays alive past idle grace; turn 2 deletes cron-1; retires.
    let body = r#"
turn=0
while IFS= read -r line; do
    turn=$((turn + 1))
    printf '%s\n' "$line" >> "$LOG"
    if [ "$turn" -eq 1 ]; then
        printf '%s\n' '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"tu-cron-1","name":"CronCreate","input":{"cron":"*/5 * * * *","prompt":"ping","recurring":true}}]}}'
        printf '%s\n' '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu-cron-1","content":"{\"id\":\"cron-1\"}"}]}}'
        printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"scheduled"}'
    else
        printf '%s\n' '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"tu-del-1","name":"CronDelete","input":{"id":"cron-1"}}]}}'
        printf '%s\n' '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu-del-1","content":"deleted"}]}}'
        printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"cancelled"}'
    fi
done
"#;
    let harness = Harness::build(
        &preamble(),
        body,
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            resident_idle: Some(Duration::from_millis(200)),
            ..Adoption::default()
        },
    )
    .await;

    harness.send("create cron");
    until("turn 1 settled", || harness.state().phase == Phase::Idle && log_lines(&harness).len() == 1).await;

    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        harness.registry.residents.lock().unwrap().contains_key(SESSION),
        "resident must not retire while CronCreate job is active"
    );

    harness.send("delete cron");
    until("turn 2 settled", || harness.state().phase == Phase::Idle && log_lines(&harness).len() == 2).await;
    until("resident to retire after CronDelete", || {
        !harness.registry.residents.lock().unwrap().contains_key(SESSION)
    })
    .await;

    // Replay path: re-attached resident whose stdout history created a cron job stays alive past grace.
    let history = format!(
        "{}\n\
         printf '%s\\n' '{{\"type\":\"assistant\",\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"tool_use\",\"id\":\"tu-r1\",\"name\":\"CronCreate\",\"input\":{{\"cron\":\"*/5 * * * *\",\"recurring\":true}}}}]}}}}'\n\
         printf '%s\\n' '{{\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"tool_result\",\"tool_use_id\":\"tu-r1\",\"content\":\"{{\\\"id\\\":\\\"cron-replayed\\\"}}\"}}]}}}}'\n\
         printf '%s\\n' '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"done\"}}'",
        preamble(),
    );
    let replayed = Harness::build(
        &history,
        instant_reply_and_track_eof(),
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            attach: Some(Witness::None),
            resident_idle: Some(Duration::from_millis(200)),
            ..Adoption::default()
        },
    )
    .await;
    until("replayed session idle", || replayed.state().phase == Phase::Idle).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        replayed.registry.residents.lock().unwrap().contains_key(SESSION),
        "replayed CronCreate job must keep resident alive past idle grace"
    );
}

#[tokio::test]
async fn schedule_wakeup_blocks_until_expiry_then_starts_grace() {
    // Backdate the tool_result timestamp by WAKEUP_SLACK (30 s) so
    // `ts + delaySeconds(1) + 30s_slack = now + ~1 s` expires inside the test.
    let ts = iso8601(SystemTime::now() - Duration::from_secs(30));
    let body = format!(
        r#"
while IFS= read -r line; do
    printf '%s\n' "$line" >> "$LOG"
    printf '%s\n' '{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"tool_use","id":"tu-wk","name":"ScheduleWakeup","input":{{"delaySeconds":1}}}}]}}}}'
    printf '%s\n' '{{"type":"user","timestamp":"{ts}","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"tu-wk","content":"scheduled"}}]}}}}'
    printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"sleeping"}}'
done
"#
    );
    let harness = Harness::build(
        &preamble(),
        &body,
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            resident_idle: Some(Duration::from_millis(200)),
            ..Adoption::default()
        },
    )
    .await;

    harness.send("wake up later");
    until("turn settled", || harness.state().phase == Phase::Idle && log_lines(&harness).len() == 1).await;

    // Still alive past idle grace (200 ms) while ScheduleWakeup is pending.
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(
        harness.registry.residents.lock().unwrap().contains_key(SESSION),
        "resident must stay alive until ScheduleWakeup expires"
    );

    // After fire_at passes without a spontaneous turn, ScheduledExpiry triggers and full grace retires it.
    until("resident to retire after ScheduleWakeup expires", || {
        !harness.registry.residents.lock().unwrap().contains_key(SESSION)
    })
    .await;
}

#[tokio::test]
async fn non_mcp_child_process_blocks_idle_exit_until_child_exits() {
    let body = r#"
while IFS= read -r line; do
    printf '%s\n' "$line" >> "$LOG"
    sleep 60 &
    printf '%s\n' "$!" > "${GO}.child_pid"
    printf '{"type":"result","subtype":"success","is_error":false,"result":"spawned"}\n'
done
"#;
    let harness = Harness::build(
        &preamble(),
        body,
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            resident_idle: Some(Duration::from_millis(150)),
            ..Adoption::default()
        },
    )
    .await;

    harness.send("spawn child");
    let pid_file = harness.go.with_extension("child_pid");
    until("child pid recorded and turn settled", || {
        pid_file.exists() && harness.state().phase == Phase::Idle
    })
    .await;
    let child_pid: u32 = std::fs::read_to_string(&pid_file)
        .expect("child pid")
        .trim()
        .parse()
        .expect("numeric pid");

    // Must remain alive past multiple idle grace intervals while `sleep 60` runs.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        harness.registry.residents.lock().unwrap().contains_key(SESSION),
        "resident must not retire while a non-MCP child process is alive"
    );

    // End the non-MCP child process; resident now retires cleanly after grace.
    unsafe { libc::kill(child_pid as libc::pid_t, libc::SIGKILL) };
    until("resident to retire after non-MCP child exits", || {
        !harness.registry.residents.lock().unwrap().contains_key(SESSION)
    })
    .await;
}

#[tokio::test]
async fn replay_rate_limit_after_result_does_not_open_ghost_turn() {
    let history = format!(
        "{}\n\
         printf '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"done\"}}\\n'\n\
         printf '{{\"type\":\"rate_limit_event\",\"rate_limit_info\":{{\"status\":\"allowed\",\"unifiedWindows\":null}}}}\\n'",
        preamble(),
    );
    let harness = Harness::build(
        &history,
        instant_reply_and_track_eof(),
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            attach: Some(Witness::None),
            ..Adoption::default()
        },
    )
    .await;

    until("replay settled as Idle", || harness.state().phase == Phase::Idle).await;
    assert_eq!(
        harness.record().payload.turn_at,
        None,
        "RateLimit after Result in replay must not persist a ghost turn_at"
    );
}

#[tokio::test]
async fn deliver_racing_retiring_parks_until_resident_is_removed() {
    let body = r#"
while IFS= read -r line; do
    printf '%s\n' "$line" >> "$LOG"
    printf '{"type":"result","subtype":"success","is_error":false,"result":"ok"}\n'
done
touch "${GO}.retiring"
sleep 0.35
"#;
    let harness = Harness::build(
        &preamble(),
        body,
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            resident_idle: Some(Duration::from_millis(150)),
            ..Adoption::default()
        },
    )
    .await;

    harness.send("first");
    let retiring_marker = harness.go.with_extension("retiring");
    until("retire stdin EOF reached", || retiring_marker.exists()).await;

    // Driver is now `self.retiring == true` while fake claude sleeps 350 ms before exiting.
    let landed = harness.post_at(Pending::new("racing msg", harness.recipe(Fingerprint::default())), Placement::default());
    // Must not resolve with Ok (would drop the message into a dying driver).
    assert!(landed.await.is_err(), "racing Cmd::Deliver must park and drop for cold-resume retry");
    // By the time `landed` wakes up, `residents` and `journal` must already be released.
    assert!(
        !harness.registry.residents.lock().unwrap().contains_key(SESSION),
        "residents entry must be cleared before parked deliveries wake up"
    );
    assert!(
        harness.registry.host.journal.read().iter().all(|r| r.session_id != SESSION),
        "journal must be cleared before parked deliveries wake up"
    );
}

#[tokio::test]
async fn archive_retires_idle_resident_immediately_and_rejects_busy() {
    let harness = Harness::build(
        &preamble(),
        hold_until_released(),
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            // Very long idle grace so only archive itself can trigger retirement.
            resident_idle: Some(Duration::from_secs(3600)),
            ..Adoption::default()
        },
    )
    .await;

    harness.send("working");
    until("turn working", || harness.state().phase == Phase::Working).await;

    let err = harness
        .providers
        .archive(Source::Claude, SESSION)
        .await
        .expect_err("archive must refuse a working Claude session");
    assert!(err.contains("running"), "unexpected error: {err}");
    assert!(!crate::sessions::claude::archive::is_claude_archived(&harness.registry.host.paths, SESSION));

    harness.release();
    until("turn idle", || harness.state().phase == Phase::Idle).await;

    harness
        .providers
        .archive(Source::Claude, SESSION)
        .await
        .expect("archive of idle resident must succeed and retire immediately");
    assert!(
        !harness.registry.residents.lock().unwrap().contains_key(SESSION),
        "archive must retire the live resident before returning"
    );
    assert!(crate::sessions::claude::archive::is_claude_archived(&harness.registry.host.paths, SESSION));

    harness
        .providers
        .unarchive(Source::Claude, SESSION)
        .await
        .expect("unarchive must succeed");
    assert!(!crate::sessions::claude::archive::is_claude_archived(&harness.registry.host.paths, SESSION));
}

#[tokio::test]
async fn adopted_archived_idle_retires_while_scheduled_stays_and_stale_retires() {
    // 1. Adopted archived idle resident retires immediately even when resident_idle is None.
    let idle_history = format!(
        "{}\nprintf '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"done\"}}\\n'",
        preamble()
    );
    let archived_idle = Harness::build(
        &idle_history,
        instant_reply_and_track_eof(),
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            attach: Some(Witness::None),
            resident_idle: None,
            archived: true,
            ..Adoption::default()
        },
    )
    .await;
    until("adopted archived idle resident retires immediately", || {
        !archived_idle.registry.residents.lock().unwrap().contains_key(SESSION)
    })
    .await;

    // 2. Adopted archived resident with active CronCreate stays alive.
    let cron_history = format!(
        "{}\n\
         printf '%s\\n' '{{\"type\":\"assistant\",\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"tool_use\",\"id\":\"tu-ac\",\"name\":\"CronCreate\",\"input\":{{\"cron\":\"*/5 * * * *\",\"recurring\":true}}}}]}}}}'\n\
         printf '%s\\n' '{{\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"tool_result\",\"tool_use_id\":\"tu-ac\",\"content\":\"{{\\\"id\\\":\\\"cron-arch\\\"}}\"}}]}}}}'\n\
         printf '%s\\n' '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"done\"}}'",
        preamble()
    );
    let archived_cron = Harness::build(
        &cron_history,
        instant_reply_and_track_eof(),
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            attach: Some(Witness::None),
            resident_idle: Some(Duration::from_millis(150)),
            archived: true,
            ..Adoption::default()
        },
    )
    .await;
    until("archived cron replay settled", || archived_cron.state().phase == Phase::Idle).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(
        archived_cron.registry.residents.lock().unwrap().contains_key(SESSION),
        "adopted archived resident with active CronCreate must stay alive"
    );

    // 3. Adopted archived resident stuck on a pending AskUserQuestion with a stale
    //    transcript cancels the question, withdraws the ghost turn, and retires cleanly.
    let question_history = format!(
        "{}\n\
         printf '{{\"type\":\"control_request\",\"request_id\":\"req-stale-q\",\"request\":{{\"subtype\":\"can_use_tool\",\"tool_name\":\"AskUserQuestion\",\"tool_use_id\":\"tu-stale-q\",\"input\":{{\"questions\":[{{\"question\":\"proceed?\",\"header\":\"Q\",\"options\":[{{\"label\":\"Yes\",\"description\":\"go\"}}],\"multiSelect\":false}}]}}}}}}\\n'",
        preamble()
    );
    let stale_archived = Harness::build(
        &question_history,
        instant_reply_and_track_eof(),
        Duration::from_secs(3600),
        Duration::from_millis(100),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            attach: Some(Witness::None),
            // Backdated transcript (2020) easily exceeds stale_archived_after.
            transcript: Some(r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"tu-stale-q","name":"AskUserQuestion"}]}}"#.to_string()),
            resident_idle: None,
            stale_archived_after: Duration::from_secs(60),
            archived: true,
            ..Adoption::default()
        },
    )
    .await;
    until("stale archived resident retires", || {
        !stale_archived.registry.residents.lock().unwrap().contains_key(SESSION)
    })
    .await;
    let stored_q = stale_archived
        .registry
        .host
        .questions()
        .get("req-stale-q")
        .expect("question recorded");
    assert_eq!(
        stored_q.state,
        QuestionState::Cancelled,
        "stale archived retirement must cancel pending questions"
    );
}
