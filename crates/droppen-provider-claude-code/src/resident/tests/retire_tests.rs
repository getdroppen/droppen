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
    // L5: `delaySeconds: 10` is clamped up to Claude Code's 60 s minimum.
    // Backdate the tool_result timestamp by 87 s so:
    //   - without the 60 s clamp: ts + 10s + 30s = now - 47s (would expire immediately)
    //   - with the 60 s clamp:    ts + 60s + 30s = now + ~3s (blocks past 200 ms grace
    //     even under CI CPU contention, then expires well inside `until`'s 10 s timeout)
    let ts = iso8601(SystemTime::now() - Duration::from_secs(87));
    let body = format!(
        r#"
while IFS= read -r line; do
    printf '%s\n' "$line" >> "$LOG"
    printf '%s\n' '{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"tool_use","id":"tu-wk","name":"ScheduleWakeup","input":{{"delaySeconds":10}}}}]}}}}'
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
async fn unarchive_claude_clears_dangerous_pick_before_restoring_and_preserves_on_refusal() {
    struct ClaudePicks {
        paths: Arc<droppen_instance::paths::Paths>,
        permission: std::sync::Mutex<Option<String>>,
        cleared_while_archived: std::sync::atomic::AtomicBool,
    }
    impl droppen_provider::PermissionPicks for ClaudePicks {
        fn fell_back(&self, _source: Source, _id: &str, permission: &str) {
            *self.permission.lock().unwrap() = Some(permission.to_string());
        }
        fn clear_permission(&self, _source: Source, id: &str) {
            assert!(
                crate::sessions::claude::archive::is_claude_archived(&self.paths, id),
                "clear_permission must run BEFORE unarchive removes the Claude archive marker"
            );
            self.cleared_while_archived
                .store(true, std::sync::atomic::Ordering::SeqCst);
            let mut held = self.permission.lock().unwrap();
            if held.as_deref().is_some_and(droppen_provider::models::is_dangerous_permission) {
                *held = None;
            }
        }
    }

    let harness = Harness::build(
        &preamble(),
        instant_reply_and_track_eof(),
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            resident_idle: Some(Duration::from_secs(3600)),
            ..Adoption::default()
        },
    )
    .await;
    let picks = Arc::new(ClaudePicks {
        paths: harness.registry.host.paths.clone(),
        permission: std::sync::Mutex::new(Some("bypassPermissions".into())),
        cleared_while_archived: std::sync::atomic::AtomicBool::new(false),
    });
    harness.registry.host.attach_picks(picks.clone());

    // 1. Refused unarchive on active session never clears bypassPermissions.
    harness
        .providers
        .unarchive(Source::Claude, SESSION)
        .await
        .expect_err("active session unarchive must fail");
    assert_eq!(picks.permission.lock().unwrap().as_deref(), Some("bypassPermissions"));
    assert!(!picks.cleared_while_archived.load(std::sync::atomic::Ordering::SeqCst));

    // 2. Archive, seed a clashed dangerous pick, then run two concurrent unarchives.
    harness.providers.archive(Source::Claude, SESSION).await.expect("archive");
    *picks.permission.lock().unwrap() = Some("bypassPermissions".into());
    let (r1, r2) = tokio::join!(
        harness.providers.unarchive(Source::Claude, SESSION),
        harness.providers.unarchive(Source::Claude, SESSION),
    );
    assert_ne!(r1.is_ok(), r2.is_ok(), "exactly one concurrent unarchive must succeed: r1={r1:?} r2={r2:?}");
    assert!(picks.cleared_while_archived.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(picks.permission.lock().unwrap().as_deref(), None);

    // 3. Re-pick bypassPermissions immediately after unarchive; a late duplicate
    //    unarchive fails and leaves the new pick intact.
    *picks.permission.lock().unwrap() = Some("bypassPermissions".into());
    harness
        .providers
        .unarchive(Source::Claude, SESSION)
        .await
        .expect_err("late duplicate unarchive must fail");
    assert_eq!(picks.permission.lock().unwrap().as_deref(), Some("bypassPermissions"));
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

#[tokio::test]
async fn h1_failing_process_lister_blocks_idle_adopted_and_stale_retirement() {
    let failing_cache = || children::ProcessTableCache::with_lister(Arc::new(|| Box::pin(async { None })));

    // 1. Idle resident must NOT retire when `ps` fails/times out.
    let idle = Harness::build(
        &preamble(),
        instant_reply_and_track_eof(),
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            resident_idle: Some(Duration::from_millis(120)),
            process_cache: Some(failing_cache()),
            ..Adoption::default()
        },
    )
    .await;
    idle.send("hello");
    until("idle turn done", || idle.state().phase == Phase::Idle && log_lines(&idle).len() == 1).await;
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert!(
        idle.registry.residents.lock().unwrap().contains_key(SESSION),
        "H1: idle_shutdown must fail closed when process listing returns None"
    );

    // 2. Adopted archived idle resident must NOT retire when `ps` fails.
    let idle_history = format!(
        "{}\nprintf '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"done\"}}\\n'",
        preamble()
    );
    let adopted = Harness::build(
        &idle_history,
        instant_reply_and_track_eof(),
        Duration::from_secs(3600),
        Duration::from_millis(100),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            attach: Some(Witness::None),
            resident_idle: Some(Duration::from_millis(120)),
            archived: true,
            process_cache: Some(failing_cache()),
            ..Adoption::default()
        },
    )
    .await;
    until("adopted idle settled", || adopted.state().phase == Phase::Idle).await;
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert!(
        adopted.registry.residents.lock().unwrap().contains_key(SESSION),
        "H1: check_archived_on_settle must fail closed when process listing returns None"
    );

    // 3. Adopted archived stale question resident must NOT retire or cancel question when `ps` fails.
    let question_history = format!(
        "{}\n\
         printf '{{\"type\":\"control_request\",\"request_id\":\"req-h1-q\",\"request\":{{\"subtype\":\"can_use_tool\",\"tool_name\":\"AskUserQuestion\",\"tool_use_id\":\"tu-h1-q\",\"input\":{{\"questions\":[{{\"question\":\"proceed?\",\"header\":\"Q\",\"options\":[{{\"label\":\"Yes\",\"description\":\"go\"}}],\"multiSelect\":false}}]}}}}}}\\n'",
        preamble()
    );
    let stale = Harness::build(
        &question_history,
        instant_reply_and_track_eof(),
        Duration::from_secs(3600),
        Duration::from_millis(100),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            attach: Some(Witness::None),
            transcript: Some(r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"tu-h1-q","name":"AskUserQuestion"}]}}"#.to_string()),
            resident_idle: None,
            stale_archived_after: Duration::from_secs(60),
            archived: true,
            process_cache: Some(failing_cache()),
            ..Adoption::default()
        },
    )
    .await;
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert!(
        stale.registry.residents.lock().unwrap().contains_key(SESSION),
        "H1: maybe_retire_stale_archived must fail closed when process listing returns None"
    );
    let stored_q = stale.registry.host.questions().get("req-h1-q").expect("question");
    assert_eq!(stored_q.state, QuestionState::Pending, "question must stay Pending when probe fails");
}

#[tokio::test]
async fn h2_schedule_wakeup_survives_background_task_spontaneous_turn_and_replay_user_turn() {
    // 1. Live: turn 1 starts background task `bg-1` AND schedules `ScheduleWakeup(delaySeconds: 60)`.
    //    When `bg-1` finishes, CLI sends `task_notification` (emptying `background`) and opens a
    //    spontaneous turn (`assistant` + `result`). `ScheduleWakeup` must NOT be cleared!
    let body = r#"
if IFS= read -r line; then
    printf '%s\n' "$line" >> "$LOG"
    printf '%s\n' '{"type":"system","subtype":"task_started","task_id":"bg-1","task_type":"local_bash","description":"run tests"}'
    printf '%s\n' '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"tu-wk-h2","name":"ScheduleWakeup","input":{"delaySeconds":60}}]}}'
    printf '%s\n' '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu-wk-h2","content":"scheduled"}]}}'
    printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"started"}'
fi
while [ ! -f "${GO%/*}/bg_done" ]; do sleep 0.02; done
printf '%s\n' '{"type":"system","subtype":"task_notification","task_id":"bg-1","status":"completed"}'
printf '%s\n' '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"tests finished"}]}}'
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"tests finished"}'
touch "${GO}.spontaneous_done"
while IFS= read -r line; do
    printf '%s\n' "$line" >> "$LOG"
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

    harness.send("start bg + wakeup");
    until("bg task active", || harness.state().phase == Phase::Idle && harness.state().background == 1).await;
    harness.nudge("bg_done");
    let done_marker = harness.go.with_extension("spontaneous_done");
    until("spontaneous turn settled and bg cleared", || {
        done_marker.exists() && harness.state().background == 0 && harness.state().phase == Phase::Idle
    })
    .await;

    // Must stay alive well past 2x idle grace (150ms) because ScheduleWakeup is still pending!
    tokio::time::sleep(Duration::from_millis(450)).await;
    assert!(
        harness.registry.residents.lock().unwrap().contains_key(SESSION),
        "H2: spontaneous turn from background task completion must NOT clear ScheduleWakeup"
    );

    // 2. Replay: history has turn 1 with ScheduleWakeup(60s), followed by a completed USER turn
    //    (`init` + `assistant` + `result`). Replaying the user turn must NOT clear ScheduleWakeup!
    let now_ts = iso8601(SystemTime::now());
    let history = format!(
        "{}\n\
         printf '%s\\n' '{{\"type\":\"assistant\",\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"tool_use\",\"id\":\"tu-wk-r\",\"name\":\"ScheduleWakeup\",\"input\":{{\"delaySeconds\":60}}}}]}}}}'\n\
         printf '%s\\n' '{{\"type\":\"user\",\"timestamp\":\"{now_ts}\",\"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"tool_result\",\"tool_use_id\":\"tu-wk-r\",\"content\":\"scheduled\"}}]}}}}'\n\
         printf '%s\\n' '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"turn1\"}}'\n\
         printf '%s\\n' '{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"{SESSION}\"}}'\n\
         printf '%s\\n' '{{\"type\":\"assistant\",\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\"text\":\"user turn 2\"}}]}}}}'\n\
         printf '%s\\n' '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"turn2\"}}'",
        preamble()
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
            resident_idle: Some(Duration::from_millis(150)),
            ..Adoption::default()
        },
    )
    .await;
    until("replayed session idle", || replayed.state().phase == Phase::Idle).await;
    tokio::time::sleep(Duration::from_millis(450)).await;
    assert!(
        replayed.registry.residents.lock().unwrap().contains_key(SESSION),
        "H2: replayed user turn after ScheduleWakeup must NOT clear ScheduleWakeup"
    );
}

#[tokio::test]
async fn m1_deliver_during_archive_retirement_is_rejected_and_never_spawns_on_archived() {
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
            resident_idle: Some(Duration::from_secs(3600)),
            ..Adoption::default()
        },
    )
    .await;

    harness.send("first");
    until("first turn idle", || harness.state().phase == Phase::Idle && log_lines(&harness).len() == 1).await;

    let providers = harness.providers.clone();
    let archive_task = tokio::spawn(async move { providers.archive(Source::Claude, SESSION).await });

    let retiring_marker = harness.go.with_extension("retiring");
    until("archive retirement in flight", || retiring_marker.exists()).await;

    // A delivery arriving during Archive retirement must be explicitly rejected
    // (never parked-and-cold-resumed onto the archived session).
    let recipe = harness.recipe(Fingerprint::default());
    let send_err = harness
        .registry
        .deliver(harness.providers.gate(), SESSION, Outbound::text("racing archive msg"), recipe.clone())
        .await
        .expect_err("deliver during archive retirement must be rejected");
    assert!(
        send_err.to_string().contains("archived") || send_err.to_string().contains("archiving"),
        "unexpected error: {send_err}"
    );

    archive_task.await.expect("archive task join").expect("archive succeeds");
    assert!(crate::sessions::claude::archive::is_claude_archived(&harness.registry.host.paths, SESSION));
    assert!(
        !harness.registry.residents.lock().unwrap().contains_key(SESSION),
        "M1: no live resident may remain on an archived session"
    );
    assert!(
        std::fs::read_to_string(&harness.spawns).unwrap_or_default().is_empty(),
        "M1: racing send must NOT cold-start a fresh resident onto an archived session"
    );

    // Direct deliver onto an already-archived session must also fail without spawning.
    let direct_err = harness
        .registry
        .deliver(harness.providers.gate(), SESSION, Outbound::text("after archive msg"), recipe)
        .await
        .expect_err("deliver onto archived session must be refused");
    assert!(direct_err.to_string().contains("archived"), "unexpected error: {direct_err}");
    assert!(!harness.registry.residents.lock().unwrap().contains_key(SESSION));
}

#[tokio::test]
async fn m2_deliver_during_finish_window_succeeds_without_busy_and_spawns_one_process() {
    let body = r#"
while IFS= read -r line; do
    printf '%s\n' "$line" >> "$LOG"
    printf '{"type":"result","subtype":"success","is_error":false,"result":"ok"}\n'
    exit 0
done
"#;
    let harness = Harness::build(
        &preamble(),
        body,
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption::default(),
    )
    .await;

    // Seed a transcript so cold-resume uses `--resume`.
    let project = crate::claude_roots::ClaudeRoots::of(&harness.registry.host.paths)
        .projects_dir(droppen_instance::paths::ClaudeRoot::Local)
        .join("-ws");
    std::fs::create_dir_all(&project).expect("project dir");
    std::fs::write(project.join(format!("{SESSION}.jsonl")), "{}\n").expect("seed transcript");

    // T1: deterministically pause `Driver::finish()` right AFTER `lease.release()`
    // and BEFORE removing `residents` / closing `rx`, so the concurrent `deliver()`
    // below is guaranteed to land inside the exact `finish()` window rather than
    // hitting the live process before exit.
    let (entered_finish, release_finish) = harness.registry.install_finish_pause();

    // Trigger turn 1 so fake claude replies and exits immediately (entering `finish()`).
    harness.send("turn 1");
    tokio::time::timeout(Duration::from_secs(10), entered_finish)
        .await
        .expect("timed out waiting for Driver::finish()")
        .expect("finish pause sender dropped");

    // `Driver::finish()` is now paused with `residents` still holding the old handle
    // and `rx` still open (after `lease.release()`). Fire `deliver()` concurrently!
    let reg = harness.registry.clone();
    let providers = harness.providers.clone();
    let recipe = harness.recipe(Fingerprint::default());
    let send_task = tokio::spawn(async move {
        reg.deliver(providers.gate(), SESSION, Outbound::text("turn 2 across finish"), recipe)
            .await
    });
    // Give `deliver()` time to send `Cmd::Deliver` into the paused driver's `rx`
    // and begin awaiting `recorded`.
    tokio::time::sleep(Duration::from_millis(60)).await;

    // Release `Driver::finish()`: it removes `residents`, closes + drains `rx`,
    // drops `recorded`, and `deliver()` transparently cold-resumes without `Busy`.
    let _ = release_finish.send(());

    send_task
        .await
        .expect("send task join")
        .expect("M2/T1: deliver during exact finish() window must succeed cleanly without Busy");

    until("turn 2 delivered to replacement", || {
        std::fs::read_to_string(&harness.after)
            .unwrap_or_default()
            .contains("turn 2 across finish")
    })
    .await;
    let spawns: Vec<String> = std::fs::read_to_string(&harness.spawns)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(spawns.len(), 1, "M2: must spawn exactly one replacement process: {spawns:?}");
}

#[tokio::test]
async fn m3_sigterm_ignored_fails_parked_deliver_in_bounded_time_and_releases_boot_semaphore() {
    // Fake claude traps SIGTERM and ignores stdin EOF so retirement hits TimedOut.
    let stubborn = r#"
trap '' TERM
while IFS= read -r line; do
    printf '%s\n' "$line" >> "$LOG"
done
touch "${GO}.eof"
n=0
while [ "$n" -lt 300 ]; do
    [ -d "$(dirname "$GO")" ] || exit 0
    sleep 0.05
    n=$((n + 1))
done
"#;
    let idle_history = format!(
        "{}\nprintf '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"done\"}}\\n'",
        preamble()
    );
    let harness = Harness::build(
        &idle_history,
        stubborn,
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            attach: Some(Witness::None),
            resident_idle: None,
            close_grace: Duration::from_millis(120),
            retire_term_grace: Duration::from_millis(150),
            boot_retire_concurrency: 1,
            archived: true,
            ..Adoption::default()
        },
    )
    .await;

    let eof_marker = harness.go.with_extension("eof");
    until("stubborn process saw stdin EOF", || eof_marker.exists()).await;

    // Park a Deliver while retiring (during StdinClosed/SigtermSent): must reject in bounded time!
    let rx = harness.post_at(Pending::new("msg while wedged", harness.recipe(Fingerprint::default())), Placement::default());
    let outcome = tokio::time::timeout(Duration::from_secs(3), rx)
        .await
        .expect("M3: parked delivery must not hang forever when SIGTERM is ignored")
        .expect("M3: driver must reply Rejected instead of dropping silently");
    match outcome {
        LandOutcome::Rejected(msg) => assert!(msg.contains("SIGTERM"), "unexpected rejection: {msg}"),
        LandOutcome::Landed(_) => panic!("expected Rejected on SIGTERM timeout"),
    }

    // Boot semaphore slot MUST be released after timeout so other archived sessions do not starve.
    assert_eq!(
        harness.registry.retire_semaphore.available_permits(),
        1,
        "M3: retire_semaphore permit must be released after SIGTERM timeout"
    );

    // Subsequent Deliver after TimedOut must fail immediately too.
    let rx2 = harness.post_at(Pending::new("msg after timeout", harness.recipe(Fingerprint::default())), Placement::default());
    let outcome2 = tokio::time::timeout(Duration::from_secs(1), rx2)
        .await
        .expect("immediate rejection after timeout")
        .expect("rejected");
    assert!(matches!(outcome2, LandOutcome::Rejected(_)));
}

#[tokio::test]
async fn m5_replay_ghost_background_task_dropped_despite_unrelated_non_mcp_child() {
    // History records a `task_started` whose output directory is empty (ghost task),
    // AND the fake claude spawns an unrelated `sleep 60 &` child process.
    let history = format!(
        "{}\n\
         sleep 60 &\n\
         printf '%s\\n' \"$!\" > \"${{GO}}.child_pid\"\n\
         printf '{{\"type\":\"system\",\"subtype\":\"task_started\",\"task_id\":\"ghost-1\",\"task_type\":\"local_bash\",\"description\":\"old\"}}\\n'\n\
         printf '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"done\"}}\\n'",
        preamble()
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
            resident_idle: Some(Duration::from_millis(150)),
            ..Adoption::default()
        },
    )
    .await;

    let pid_file = harness.go.with_extension("child_pid");
    until("replay settled and child pid written", || {
        pid_file.exists() && harness.state().phase == Phase::Idle
    })
    .await;
    // M5: ghost background task MUST be dropped despite the unrelated non-MCP child!
    assert_eq!(
        harness.state().background,
        0,
        "M5: unrelated non-MCP child must NOT corroborate a replayed ghost background task"
    );

    // The live non-MCP child still protects idle retirement on its own until it exits.
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(
        harness.registry.residents.lock().unwrap().contains_key(SESSION),
        "live non-MCP child must still block idle retirement directly"
    );
    let child_pid: u32 = std::fs::read_to_string(&pid_file).expect("pid").trim().parse().expect("u32");
    unsafe { libc::kill(child_pid as libc::pid_t, libc::SIGKILL) };
    until("resident retires once non-MCP child exits", || {
        !harness.registry.residents.lock().unwrap().contains_key(SESSION)
    })
    .await;
}

#[tokio::test]
async fn m6_and_l1_stale_archived_respects_queue_and_non_destructive_unarchive_before_permit() {
    // M6: stale archived resident holding a queued message must NOT retire and fail the queue.
    let stale_q_history = format!(
        "{}\n\
         printf '{{\"type\":\"control_request\",\"request_id\":\"req-m6-q\",\"request\":{{\"subtype\":\"can_use_tool\",\"tool_name\":\"AskUserQuestion\",\"tool_use_id\":\"tu-m6-q\",\"input\":{{\"questions\":[{{\"question\":\"q?\",\"header\":\"Q\",\"options\":[{{\"label\":\"Yes\",\"description\":\"go\"}}],\"multiSelect\":false}}]}}}}}}\\n'",
        preamble()
    );
    let m6 = Harness::build(
        &stale_q_history,
        instant_reply_and_track_eof(),
        Duration::from_secs(3600),
        Duration::from_millis(100),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            attach: Some(Witness::None),
            queued: vec![Queued {
                id: "q-keep-1".into(),
                text: "do not fail me".into(),
                images: Vec::new(),
                files: Vec::new(),
                fingerprint: Fingerprint::default(),
                steered: false,
                rotation_attempt: 0,
                continuation: None,
                inherited_permission: false,
            }],
            transcript: Some(r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"tu-m6-q","name":"AskUserQuestion"}]}}"#.to_string()),
            resident_idle: None,
            stale_archived_after: Duration::from_secs(60),
            archived: true,
            ..Adoption::default()
        },
    )
    .await;
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert!(
        m6.registry.residents.lock().unwrap().contains_key(SESSION),
        "M6: stale archived resident with queued messages must NOT retire"
    );
    assert_eq!(m6.state().queued, 1, "queued message must remain intact");

    // L1: stale archived question with boot semaphore full -> unarchive BEFORE permit frees ->
    // must NOT cancel question or retire!
    let l1_history = format!(
        "{}\n\
         printf '{{\"type\":\"control_request\",\"request_id\":\"req-l1-q\",\"request\":{{\"subtype\":\"can_use_tool\",\"tool_name\":\"AskUserQuestion\",\"tool_use_id\":\"tu-l1-q\",\"input\":{{\"questions\":[{{\"question\":\"q?\",\"header\":\"Q\",\"options\":[{{\"label\":\"Yes\",\"description\":\"go\"}}],\"multiSelect\":false}}]}}}}}}\\n'",
        preamble()
    );
    // Start with boot_retire_concurrency = 0 permits initially? No, use 1 and test non-blocking retry
    // by holding the sole permit before unarchiving! To hold the permit before settle, let's test
    // with `stale_archived_after = 60s` and `boot_retire_concurrency = 0` is awkward; instead use
    // `boot_retire_concurrency = 1`, acquire permit via `add_permits(0)` after `Harness::build`?
    // Even cleaner: use a fresh `boot_retire_concurrency = 1` where `archived = false` at boot,
    // acquire the sole permit, archive on disk, wait >150ms (watchdog runs `maybe_retire_stale_archived`
    // and sees 0 permits -> sets `pending_boot_retire` WITHOUT touching question!), then unarchive,
    // then release the permit -> question MUST stay Pending and resident MUST stay alive!
    let l1 = Harness::build(
        &l1_history,
        instant_reply_and_track_eof(),
        Duration::from_secs(3600),
        Duration::from_millis(60),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            attach: Some(Witness::None),
            transcript: Some(r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"tu-l1-q","name":"AskUserQuestion"}]}}"#.to_string()),
            resident_idle: None,
            stale_archived_after: Duration::from_secs(60),
            boot_retire_concurrency: 1,
            archived: false,
            ..Adoption::default()
        },
    )
    .await;
    until("question recorded", || l1.registry.host.questions().get("req-l1-q").is_some()).await;
    let held_permit = l1.registry.retire_semaphore.clone().acquire_owned().await.expect("permit");
    crate::sessions::claude::archive::archive_claude_session(&l1.registry.host.paths, SESSION)
        .await
        .expect("archive on disk");
    // Watchdog runs stale check while permit is held: must NOT cancel the question!
    tokio::time::sleep(Duration::from_millis(220)).await;
    assert_eq!(
        l1.registry.host.questions().get("req-l1-q").expect("q").state,
        QuestionState::Pending,
        "L1: question must NOT be cancelled while waiting for boot semaphore permit"
    );
    // Unarchive before releasing the permit: must stay alive and keep question Pending.
    crate::sessions::claude::archive::unarchive_claude_session(&l1.registry.host.paths, SESSION)
        .await
        .expect("unarchive");
    drop(held_permit);
    tokio::time::sleep(Duration::from_millis(220)).await;
    assert!(
        l1.registry.residents.lock().unwrap().contains_key(SESSION),
        "L1: unarchived session must stay alive after permit frees"
    );
    assert_eq!(
        l1.registry.host.questions().get("req-l1-q").expect("q").state,
        QuestionState::Pending,
        "L1: question must remain Pending after unarchive"
    );
}

#[tokio::test]
async fn l3_full_grace_period_restarts_after_non_mcp_child_clears() {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    let grace = Duration::from_millis(350);
    let target_pid = Arc::new(AtomicU32::new(0));
    let saw_child = Arc::new(AtomicBool::new(false));
    let cleared_at: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));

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
            resident_idle: Some(grace),
            process_cache: Some(children::ProcessTableCache::with_lister(Arc::new({
                let target_pid = Arc::clone(&target_pid);
                let saw_child = Arc::clone(&saw_child);
                let cleared_at = Arc::clone(&cleared_at);
                move || {
                    let target_pid = Arc::clone(&target_pid);
                    let saw_child = Arc::clone(&saw_child);
                    let cleared_at = Arc::clone(&cleared_at);
                    Box::pin(async move {
                        let procs = droppen_base::procs::list_processes().await;
                        let pid = target_pid.load(Ordering::SeqCst);
                        if pid == 0 {
                            return procs;
                        }
                        let Some(list) = procs.as_deref() else {
                            return procs;
                        };
                        if list.iter().any(|p| p.pid == pid) {
                            saw_child.store(true, Ordering::SeqCst);
                        } else if saw_child.load(Ordering::SeqCst) {
                            cleared_at.lock().expect("cleared_at poisoned").get_or_insert_with(Instant::now);
                        }
                        procs
                    })
                }
            }))),
            ..Adoption::default()
        },
    )
    .await;

    harness.send("spawn child");
    let pid_file = harness.go.with_extension("child_pid");
    until("child pid written", || pid_file.exists() && harness.state().phase == Phase::Idle).await;
    let child_pid: u32 = std::fs::read_to_string(&pid_file).expect("pid").trim().parse().expect("u32");
    target_pid.store(child_pid, Ordering::SeqCst);

    // Wait for an idle probe to observe the non-MCP child (setting
    // `was_blocked_by_async_guard`) instead of sleeping a fixed duration.
    until("an idle check to see the child", || saw_child.load(Ordering::SeqCst)).await;
    assert!(harness.registry.residents.lock().unwrap().contains_key(SESSION));

    // Terminate the child once the idle guard has observed it.
    unsafe { libc::kill(child_pid as libc::pid_t, libc::SIGKILL) };

    // Wait for retirement and measure from the first post-block probe that
    // observed the child gone: the driver resets `idle_since` only after that
    // probe returns, so a full `grace` period must elapse before exit.
    until("resident retires after full post-clear grace", || {
        !harness.registry.residents.lock().unwrap().contains_key(SESSION)
    })
    .await;
    let cleared_at = cleared_at
        .lock()
        .expect("cleared_at poisoned")
        .expect("idle probe must observe child clear before retirement");
    let elapsed_after_clear = cleared_at.elapsed();
    assert!(
        elapsed_after_clear >= grace,
        "L3: full grace period must restart after non-MCP child clears (elapsed {elapsed_after_clear:?} after clear probe)"
    );
}

#[tokio::test]
async fn n3_archive_cancels_scheduled_tasks_reports_children_and_ignores_ps_failure() {
    // 1. Archive with active CronCreate + active non-MCP child succeeds, exits
    //    gracefully, and reports both in `ArchiveCleanup`.
    let body = r#"
while IFS= read -r line; do
    printf '%s\n' "$line" >> "$LOG"
    sleep 60 &
    printf '%s\n' "$!" > "${GO}.child_pid"
    printf '%s\n' '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"tu-n3","name":"CronCreate","input":{"cron":"*/5 * * * *","recurring":true}}]}}'
    printf '%s\n' '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu-n3","content":"{\"id\":\"cron-n3\"}"}]}}'
    printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"scheduled"}'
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
            resident_idle: Some(Duration::from_secs(3600)),
            ..Adoption::default()
        },
    )
    .await;

    harness.send("make cron and child");
    let pid_file = harness.go.with_extension("child_pid");
    until("turn settled and child pid written", || {
        pid_file.exists() && harness.state().phase == Phase::Idle && log_lines(&harness).len() == 1
    })
    .await;

    let cleanup = harness
        .providers
        .archive(Source::Claude, SESSION)
        .await
        .expect("N3: archive must succeed with active cron and non-MCP child");
    assert_eq!(
        cleanup.cancelled_scheduled_tasks,
        vec!["cron-n3 (*/5 * * * *)".to_string()]
    );
    let child_pid: u32 = std::fs::read_to_string(&pid_file)
        .expect("child_pid file")
        .trim()
        .parse()
        .expect("child pid u32");
    assert_eq!(
        cleanup.terminated_children,
        vec![format!("pid {child_pid}: sleep")],
        "N4/N5: terminated_children must contain basename-only pid label for the actually-stopped sleep child"
    );
    assert!(
        cleanup.surviving_children.is_empty(),
        "N5: sleep child must have been terminated by SIGTERM, not left surviving: {:?}",
        cleanup.surviving_children
    );
    assert!(
        !droppen_base::procs::alive(child_pid),
        "N5: archive must genuinely stop the same-pgid non-MCP child via SIGTERM (no manual SIGKILL needed)"
    );
    assert!(!harness.registry.residents.lock().unwrap().contains_key(SESSION));
    assert!(crate::sessions::claude::archive::is_claude_archived(&harness.registry.host.paths, SESSION));

    // 2. N4/N5: a child with secret-bearing arguments that traps SIGTERM must
    //    NOT leak credentials in `ArchiveCleanup` AND must be honestly reported
    //    in `surviving_children` (NOT `terminated_children`).
    let secret_stubborn_body = r#"
while IFS= read -r line; do
    printf '%s\n' "$line" >> "$LOG"
    /bin/sh -c 'trap "" TERM; while [ -d "'"$(dirname "$GO")"'" ]; do sleep 0.2; done' \
        secret-worker 'Authorization: Bearer ghp_unit_secret_token' 'postgres://alice:hunter2@db.local/app' &
    printf '%s\n' "$!" > "${GO}.stubborn_pid"
    printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"spawned"}'
done
"#;
    let stubborn = Harness::build(
        &preamble(),
        secret_stubborn_body,
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            resident_idle: Some(Duration::from_secs(3600)),
            ..Adoption::default()
        },
    )
    .await;
    stubborn.send("spawn stubborn child");
    let stubborn_pid_file = stubborn.go.with_extension("stubborn_pid");
    until("stubborn child spawned and turn idle", || {
        stubborn_pid_file.exists() && stubborn.state().phase == Phase::Idle && log_lines(&stubborn).len() == 1
    })
    .await;
    let stubborn_pid: u32 = std::fs::read_to_string(&stubborn_pid_file)
        .expect("stubborn_pid")
        .trim()
        .parse()
        .expect("stubborn pid u32");
    let stubborn_cleanup = stubborn
        .providers
        .archive(Source::Claude, SESSION)
        .await
        .expect("archive with SIGTERM-trapping child succeeds");
    assert!(
        stubborn_cleanup.surviving_children.iter().any(|c| c.starts_with(&format!("pid {stubborn_pid}:"))),
        "N5: SIGTERM-trapping child must be reported in surviving_children: {stubborn_cleanup:?}"
    );
    assert!(
        !stubborn_cleanup.terminated_children.iter().any(|c| c.starts_with(&format!("pid {stubborn_pid}:"))),
        "N5: surviving child must NOT be falsely listed in terminated_children: {stubborn_cleanup:?}"
    );
    for entry in stubborn_cleanup
        .terminated_children
        .iter()
        .chain(stubborn_cleanup.surviving_children.iter())
    {
        assert!(!entry.contains("ghp_unit_secret_token"), "N4: Bearer token leaked: {entry}");
        assert!(!entry.contains("hunter2"), "N4: URL password leaked: {entry}");
        assert!(!entry.contains("Bearer"), "N4: args leaked: {entry}");
    }
    unsafe { libc::kill(stubborn_pid as libc::pid_t, libc::SIGKILL) };

    // 3. N3: archive must ALSO succeed even when process table reading fails
    //    (e.g. a host without `/bin/ps` — must never deadlock archive under H1 fail-closed).
    let no_ps = Harness::build(
        &preamble(),
        instant_reply_and_track_eof(),
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            resident_idle: Some(Duration::from_secs(3600)),
            process_cache: Some(children::ProcessTableCache::with_lister(Arc::new(|| Box::pin(async { None })))),
            ..Adoption::default()
        },
    )
    .await;
    no_ps.send("hi");
    until("idle", || no_ps.state().phase == Phase::Idle && log_lines(&no_ps).len() == 1).await;
    let cleanup = no_ps
        .providers
        .archive(Source::Claude, SESSION)
        .await
        .expect("N3: archive must succeed even when process table cannot be read");
    assert!(cleanup.terminated_children.is_empty());
    assert!(!no_ps.registry.residents.lock().unwrap().contains_key(SESSION));
    assert!(crate::sessions::claude::archive::is_claude_archived(&no_ps.registry.host.paths, SESSION));
}

#[tokio::test]
async fn n1_archived_session_notification_turn_is_not_retired_on_first_speech_line() {
    // N1 regression test: a resident whose session is archived on disk while a
    // background task is active finishes that task (`task_notification`, clearing
    // `self.background` with no fresh task output file on disk so
    // `minding_background()` is false) and immediately starts a spontaneous
    // notification turn (`Event::Speech` before `on_speech` opens the turn).
    // It must NOT retire on the first Speech line and must stay alive until the
    // notification turn finishes (`result`).
    let body = r#"
while IFS= read -r line; do
    printf '%s\n' "$line" >> "$LOG"
    printf '%s\n' '{"type":"system","subtype":"task_started","task_id":"bg-n1","task_type":"local_bash","description":"bg job"}'
    printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"started"}'
    break
done
while [ ! -f "$GO" ]; do
    [ -d "$(dirname "$GO")" ] || exit 0
    sleep 0.02
done
printf '%s\n' '{"type":"system","subtype":"task_notification","task_id":"bg-n1","status":"completed"}'
printf '%s\n' '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"notification turn line 1"}]}}'
sleep 0.25
printf '%s\n' '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"notification turn line 2"}]}}'
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"notification done"}'
touch "${GO}.notified"
while IFS= read -r line; do :; done
"#;
    let harness = Harness::build(
        &preamble(),
        body,
        Duration::from_secs(3600),
        // Long watchdog so only the N1 Speech-handler bug could trigger mid-turn retirement.
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            resident_idle: None,
            close_grace: Duration::from_millis(50),
            retire_term_grace: Duration::from_millis(80),
            // T-n1: inject an empty process table so the fake shell's `sleep 0.25`
            // cannot mask a premature retirement attempt inside `Event::Speech`.
            process_cache: Some(children::ProcessTableCache::with_lister(Arc::new(|| {
                Box::pin(async { Some(Vec::new()) })
            }))),
            ..Adoption::default()
        },
    )
    .await;

    harness.send("start bg");
    until("bg task active and turn settled", || {
        harness.state().phase == Phase::Idle && harness.state().background == 1
    })
    .await;

    // Mark the session archived on disk while the background task is running.
    crate::sessions::claude::archive::archive_claude_session(&harness.registry.host.paths, SESSION)
        .await
        .expect("archive on disk");

    // Trigger background task completion + spontaneous notification turn.
    std::fs::write(&harness.go, b"").expect("go");
    until("notification turn opened on first Speech line", || {
        harness.state().phase == Phase::Working
    })
    .await;
    let notified = harness.go.with_extension("notified");
    until("notification turn completed all the way to result without early retirement", || {
        notified.exists() && harness.state().phase == Phase::Idle
    })
    .await;
    assert!(
        harness.registry.residents.lock().unwrap().contains_key(SESSION),
        "N1: resident must not retire during Event::Speech before the notification turn completes"
    );
}

#[tokio::test]
async fn t4_archived_replay_ending_in_other_line_between_turns_does_not_open_ghost_turn() {
    // T-t4: an archived session whose replay ends with an `Event::Other` line
    // (after `result`, so `replay_open` is definitively `true` at settle) while
    // its archived transcript ends cleanly on an assistant message (between turns)
    // MUST consult `transcript_is_between_turns` (which requires finding the
    // archived transcript via `find_claude_session_file_including_archived`),
    // avoid opening a ghost `turn`, and retire immediately on settle.
    let history = format!(
        "{}\n\
         printf '%s\\n' '{{\"type\":\"assistant\",\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\"text\":\"done\"}}]}}}}'\n\
         printf '%s\\n' '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"done\"}}'\n\
         printf '%s\\n' '{{\"type\":\"stream_event\",\"event\":{{\"type\":\"ping\"}}}}'",
        preamble()
    );
    let transcript = r#"{"type":"user","message":{"role":"user","content":"hi"}}
{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"done"}]}}"#;
    let harness = Harness::build(
        &history,
        instant_reply_and_track_eof(),
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            attach: Some(Witness::None),
            pending_turn: None,
            transcript: Some(transcript.to_string()),
            resident_idle: None,
            stale_archived_after: Duration::from_secs(3600),
            archived: true,
            ..Adoption::default()
        },
    )
    .await;

    until("T4: archived resident with between-turns transcript retires immediately without ghost turn", || {
        !harness.registry.residents.lock().unwrap().contains_key(SESSION)
    })
    .await;
}

#[tokio::test]
async fn archive_during_turn_end_wrap_up_succeeds_and_preserves_busy_conflicts() {
    // 1. Archive arriving while a turn is genuinely in flight must refuse
    //    immediately; archive arriving once `result` has landed and `on_result`
    //    is wrapping up (mirror still `Working`) must wait for turn close and
    //    retire cleanly instead of failing with a spurious conflict.
    let harness = Harness::build(
        &preamble(),
        hold_until_released(),
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            resident_idle: Some(Duration::from_secs(3600)),
            ..Adoption::default()
        },
    )
    .await;

    harness.send("working turn");
    until("turn working", || harness.state().phase == Phase::Working).await;

    // Genuinely active turn must still refuse immediately without blocking.
    let busy_err = tokio::time::timeout(
        Duration::from_secs(2),
        harness.providers.archive(Source::Claude, SESSION),
    )
    .await
    .expect("archive of active turn must return promptly")
    .expect_err("archive must refuse a genuinely running turn");
    assert!(busy_err.contains("running"), "unexpected error: {busy_err}");
    assert!(!crate::sessions::claude::archive::is_claude_archived(&harness.registry.host.paths, SESSION));
    assert!(harness.registry.residents.lock().unwrap().contains_key(SESSION));

    // Pause `Driver::on_result` right before `close_turn` so the published
    // mirror still reports `Phase::Working` even though `result` has arrived.
    let (entered_turn_end, release_turn_end) = harness.registry.install_turn_end_pause();
    harness.release();
    tokio::time::timeout(Duration::from_secs(10), entered_turn_end)
        .await
        .expect("timed out waiting for Driver::on_result")
        .expect("turn_end pause sender dropped");
    assert_eq!(
        harness.state().phase,
        Phase::Working,
        "precondition: mirror still shows Working during on_result wrap-up"
    );

    let sent_before = harness.registry.archive_retire_sent();
    let providers = harness.providers.clone();
    let archive_task = tokio::spawn(async move { providers.archive(Source::Claude, SESSION).await });
    until("archive Cmd::Retire queued during on_result", || {
        harness.registry.archive_retire_sent() > sent_before || archive_task.is_finished()
    })
    .await;
    let _ = release_turn_end.send(());

    archive_task
        .await
        .expect("archive task join")
        .expect("archive during turn-end wrap-up must wait and succeed");
    assert!(
        !harness.registry.residents.lock().unwrap().contains_key(SESSION),
        "archived resident must be removed before archive returns"
    );
    assert!(crate::sessions::claude::archive::is_claude_archived(
        &harness.registry.host.paths,
        SESSION
    ));

    // 2. Archive arriving during `on_result` when a follow-up message IS
    //    queued must still refuse with conflict once `pump()` opens the next
    //    turn, without dropping the queued work.
    let queued_body = r#"
while IFS= read -r line; do
    printf '%s\n' "$line" >> "$LOG"
    await_go
    rm -f "$GO"
    printf '{"type":"result","subtype":"success","is_error":false,"result":"ok"}\n'
done
"#;
    let queued = Harness::build(
        &preamble(),
        queued_body,
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            resident_idle: Some(Duration::from_secs(3600)),
            ..Adoption::default()
        },
    )
    .await;

    queued.send("turn 1");
    until("turn 1 working", || queued.state().phase == Phase::Working).await;
    queued.send("turn 2 queued");
    until("turn 2 queued", || queued.state().queued == 1).await;

    let (entered_turn_end, release_turn_end) = queued.registry.install_turn_end_pause();
    queued.release();
    tokio::time::timeout(Duration::from_secs(10), entered_turn_end)
        .await
        .expect("timed out waiting for queued Driver::on_result")
        .expect("turn_end pause sender dropped");

    let sent_before = queued.registry.archive_retire_sent();
    let providers = queued.providers.clone();
    let archive_task = tokio::spawn(async move { providers.archive(Source::Claude, SESSION).await });
    until("queued archive Cmd::Retire queued during on_result", || {
        queued.registry.archive_retire_sent() > sent_before || archive_task.is_finished()
    })
    .await;
    let _ = release_turn_end.send(());

    let err = archive_task
        .await
        .expect("queued archive task join")
        .expect_err("archive must refuse when a queued turn follows immediately");
    assert!(err.contains("running") || err.contains("queued"), "unexpected error: {err}");
    assert!(!crate::sessions::claude::archive::is_claude_archived(
        &queued.registry.host.paths,
        SESSION
    ));
    until("turn 2 started", || {
        queued.state().phase == Phase::Working && log_lines(&queued).len() == 2
    })
    .await;
    queued.release();
    until("turn 2 finished", || queued.state().phase == Phase::Idle).await;
}

#[tokio::test]
async fn archive_during_post_exit_finish_window_succeeds_even_with_stale_busy_state() {
    // 1. Process exits after interrupt (no recovery -> enters `Driver::finish`)
    //    while the mirror still reports `Phase::Working`. Archive arriving
    //    before `close_turn` / `residents.remove` must wait for teardown and
    //    succeed instead of returning a spurious 409 conflict.
    let die_on_interrupt = r#"
while IFS= read -r line; do
    printf '%s\n' "$line" >> "$LOG"
    case "$line" in
        *'"subtype":"interrupt"'*) exit 0 ;;
    esac
done
"#;
    let harness = Harness::build(
        &preamble(),
        die_on_interrupt,
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            resident_idle: Some(Duration::from_secs(3600)),
            ..Adoption::default()
        },
    )
    .await;

    harness.send("interrupted turn");
    until("turn working", || harness.state().phase == Phase::Working).await;

    let (entered_finish, release_finish) = harness.registry.install_finish_entry_pause();
    assert!(harness.providers.interrupt(Source::Claude, SESSION));
    tokio::time::timeout(Duration::from_secs(10), entered_finish)
        .await
        .expect("timed out waiting for Driver::finish entry")
        .expect("finish_entry pause sender dropped");
    assert_eq!(
        harness.state().phase,
        Phase::Working,
        "precondition: mirror still shows Working at Driver::finish entry"
    );

    let sent_before = harness.registry.archive_retire_sent();
    let providers = harness.providers.clone();
    let archive_task = tokio::spawn(async move { providers.archive(Source::Claude, SESSION).await });
    until("archive Cmd::Retire queued at finish entry", || {
        harness.registry.archive_retire_sent() > sent_before || archive_task.is_finished()
    })
    .await;
    let _ = release_finish.send(());

    archive_task
        .await
        .expect("archive task join")
        .expect("archive during post-exit finish window must wait and succeed");
    assert!(!harness.registry.residents.lock().unwrap().contains_key(SESSION));
    assert!(crate::sessions::claude::archive::is_claude_archived(
        &harness.registry.host.paths,
        SESSION
    ));

    // 2. Process exits after a turn that had a background task tracked; once
    //    `Driver::finish` reaches `lease.release()` (before `residents.remove`),
    //    stale background/queue flags must already be cleared and archiving
    //    inside that window must succeed cleanly.
    let exit_with_bg = r#"
while IFS= read -r line; do
    printf '%s\n' "$line" >> "$LOG"
    printf '{"type":"system","subtype":"task_started","task_id":"bg-exit","task_type":"local_bash","description":"job"}\n'
    printf '{"type":"result","subtype":"success","is_error":false,"result":"done"}\n'
    exit 0
done
"#;
    let bg = Harness::build(
        &preamble(),
        exit_with_bg,
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            resident_idle: Some(Duration::from_secs(3600)),
            ..Adoption::default()
        },
    )
    .await;

    let (entered_finish, release_finish) = bg.registry.install_finish_pause();
    bg.send("bg turn then exit");
    tokio::time::timeout(Duration::from_secs(10), entered_finish)
        .await
        .expect("timed out waiting for Driver::finish pause")
        .expect("finish pause sender dropped");
    assert_eq!(
        bg.state().background,
        0,
        "Driver::finish must clear stale background count before removing resident"
    );

    let sent_before = bg.registry.archive_retire_sent();
    let providers = bg.providers.clone();
    let archive_task = tokio::spawn(async move { providers.archive(Source::Claude, SESSION).await });
    until("bg archive Cmd::Retire queued during finish", || {
        bg.registry.archive_retire_sent() > sent_before || archive_task.is_finished()
    })
    .await;
    let _ = release_finish.send(());

    archive_task
        .await
        .expect("bg archive task join")
        .expect("archive during post-exit finish window with exited background task must succeed");
    assert!(!bg.registry.residents.lock().unwrap().contains_key(SESSION));
    assert!(crate::sessions::claude::archive::is_claude_archived(
        &bg.registry.host.paths,
        SESSION
    ));
}

#[tokio::test]
async fn archive_during_recover_backoff_returns_busy_promptly_and_drops_abandoned_retire() {
    // 1. Driver blocked in `Driver::recover()` backoff sleep: archive must hit
    //    the short ack timeout (1-2s) and return the original busy conflict
    //    text rather than blocking for the full retirement timeout and
    //    returning "did not stop in time to archive".
    let recover_harness = Harness::build(
        &preamble(),
        die_when_released(),
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            resident_idle: Some(Duration::from_secs(3600)),
            close_grace: Duration::from_millis(200),
            retire_term_grace: Duration::from_millis(200),
            recovery_backoff: Some([Duration::from_secs(6); 3]),
            ..Adoption::default()
        },
    )
    .await;

    recover_harness.send("crash mid-turn");
    until("turn working before crash", || recover_harness.state().phase == Phase::Working).await;
    recover_harness.release();
    until("driver entered recover backoff", || recover_harness.registry.recover_entered() >= 1).await;
    assert_eq!(
        recover_harness.state().phase,
        Phase::Working,
        "precondition: mirror stays Working during recover backoff"
    );

    let started = std::time::Instant::now();
    let err = recover_harness
        .providers
        .archive(Source::Claude, SESSION)
        .await
        .expect_err("archive during recover backoff must refuse with busy conflict");
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(3),
        "archive must fail within the short ack budget instead of waiting for retire timeout (elapsed={elapsed:?}, err={err})"
    );
    assert!(
        err.contains("running or has queued messages"),
        "expected original busy conflict text, got: {err}"
    );
    assert!(
        !err.contains("did not stop in time"),
        "must not misreport busy recover backoff as retirement timeout: {err}"
    );
    assert!(!crate::sessions::claude::archive::is_claude_archived(
        &recover_harness.registry.host.paths,
        SESSION
    ));

    // 2. Abandoned `Cmd::Retire` left in `rx` after the caller timed out or
    //    disconnected before driver acceptance must be dropped without
    //    retiring the resident even when the driver immediately becomes idle.
    let idle_harness = Harness::build(
        &preamble(),
        hold_until_released(),
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            resident_idle: Some(Duration::from_secs(3600)),
            ..Adoption::default()
        },
    )
    .await;

    idle_harness.send("turn before abandon");
    until("turn working before abandon", || idle_harness.state().phase == Phase::Working).await;

    let (entered_turn_end, release_turn_end) = idle_harness.registry.install_turn_end_pause();
    idle_harness.release();
    tokio::time::timeout(Duration::from_secs(10), entered_turn_end)
        .await
        .expect("timed out waiting for Driver::on_result")
        .expect("turn_end pause sender dropped");

    let sent_before = idle_harness.registry.archive_retire_sent();
    let closed_before = idle_harness.registry.archive_ack_closed();
    let dropped_before = idle_harness.registry.retire_dropped_closed();
    let providers = idle_harness.providers.clone();
    let archive_task = tokio::spawn(async move { providers.archive(Source::Claude, SESSION).await });
    until("abandoned Cmd::Retire queued in rx", || {
        idle_harness.registry.archive_retire_sent() > sent_before
    })
    .await;

    // Caller disconnects while `Cmd::Retire` is still unread in `rx`.
    archive_task.abort();
    let _ = archive_task.await;
    until("detached task closed ack_rx on caller disconnect", || {
        idle_harness.registry.archive_ack_closed() > closed_before
    })
    .await;

    // Release `on_result`: driver finishes closing the turn, becomes fully
    // idle (`ready == true`, `turn == None`, `queue == empty`), then pops the
    // abandoned `Cmd::Retire` and must drop it without retiring.
    let _ = release_turn_end.send(());
    until("driver dropped abandoned Cmd::Retire and stayed idle", || {
        idle_harness.registry.retire_dropped_closed() > dropped_before
            && idle_harness.state().phase == Phase::Idle
    })
    .await;
    assert!(
        idle_harness.registry.residents.lock().unwrap().contains_key(SESSION),
        "abandoned Cmd::Retire must not retire the live resident"
    );
    assert!(!crate::sessions::claude::archive::is_claude_archived(
        &idle_harness.registry.host.paths,
        SESSION
    ));

    // Confirm the resident is genuinely still alive and serves a follow-up turn.
    let log_before = log_lines(&idle_harness).len();
    idle_harness.send("still alive");
    until("follow-up turn accepted", || {
        idle_harness.state().phase == Phase::Working && log_lines(&idle_harness).len() > log_before
    })
    .await;
    idle_harness.release();
    until("follow-up turn finished", || idle_harness.state().phase == Phase::Idle).await;
}

#[tokio::test]
async fn archive_completes_after_caller_disconnects_post_ack() {
    struct RecordingPicks {
        cleared: Mutex<Vec<(Source, String)>>,
    }

    impl droppen_provider::PermissionPicks for RecordingPicks {
        fn fell_back(&self, _source: Source, _id: &str, _permission: &str) {}
        fn clear_permission(&self, source: Source, id: &str) {
            self.cleared.lock().unwrap().push((source, id.to_string()));
        }
    }

    // Fake CLI touches `${GO}.retiring` on stdin EOF, then waits for
    // `await_file exit_go` so the test can deterministically disconnect the
    // archive caller AFTER driver acceptance and BEFORE process exit.
    let slow_exit_body = r#"
while IFS= read -r line; do
    printf '%s\n' "$line" >> "$LOG"
    printf '{"type":"result","subtype":"success","is_error":false,"result":"ok"}\n'
done
touch "${GO}.retiring"
await_file exit_go
exit 0
"#;
    let harness = Harness::build(
        &preamble(),
        slow_exit_body,
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            resident_idle: Some(Duration::from_secs(3600)),
            close_grace: Duration::from_secs(10),
            ..Adoption::default()
        },
    )
    .await;

    let picks = Arc::new(RecordingPicks {
        cleared: Mutex::new(Vec::new()),
    });
    harness.registry.host.attach_picks(picks.clone());

    std::fs::create_dir_all(&harness.registry.mcp_configs_dir).expect("mcp configs dir");
    let legacy_mcp = harness.registry.mcp_configs_dir.join(format!("claude-{SESSION}.json"));
    std::fs::write(&legacy_mcp, b"{}").expect("write legacy mcp config");

    let retiring_marker = harness.go.with_extension("retiring");
    let providers = harness.providers.clone();
    let archive_task = tokio::spawn(async move { providers.archive(Source::Claude, SESSION).await });

    // Wait until driver accepted `Cmd::Retire` and closed stdin.
    until("driver accepted archive retirement and closed stdin", || retiring_marker.exists()).await;

    // Simulate HTTP client disconnect / MCP caller timeout mid-retirement.
    archive_task.abort();
    let _ = archive_task.await;

    // Let the retiring CLI exit now; the detached archive task must finish
    // writing the archive marker, clearing stored permission, and removing MCP
    // config files.
    harness.nudge("exit_go");

    until("detached archive completed after caller disconnect", || {
        !harness.registry.residents.lock().unwrap().contains_key(SESSION)
            && crate::sessions::claude::archive::is_claude_archived(&harness.registry.host.paths, SESSION)
            && picks
                .cleared
                .lock()
                .unwrap()
                .iter()
                .any(|(src, sid)| *src == Source::Claude && sid == SESSION)
            && !legacy_mcp.exists()
    })
    .await;
}

#[tokio::test]
async fn archive_ack_timeout_linearizes_with_concurrent_driver_acceptance() {
    // Deterministically hit the M4 race: `ARCHIVE_ACK_TIMEOUT` fires first in
    // `select!`, then the driver calls `ack_tx.send(Ok(()))` and starts
    // retiring BEFORE `ack_rx.close()` runs. `ack_rx.close()` + `try_recv()`
    // must observe `Ok(Ok(()))`, complete retirement + archive marker write,
    // and return `Ok` to the caller rather than returning a spurious 409 busy
    // error while leaving the retired session unarchived.
    let body = r#"
while IFS= read -r line; do
    printf '%s\n' "$line" >> "$LOG"
    await_go
    rm -f "$GO"
    printf '{"type":"result","subtype":"success","is_error":false,"result":"ok"}\n'
done
touch "${GO}.retiring"
exit 0
"#;
    let harness = Harness::build(
        &preamble(),
        body,
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            resident_idle: Some(Duration::from_secs(3600)),
            ..Adoption::default()
        },
    )
    .await;

    harness.send("turn before linearization");
    until("turn working", || harness.state().phase == Phase::Working).await;

    let (entered_turn_end, release_turn_end) = harness.registry.install_turn_end_pause();
    let (entered_before_close, release_before_close) = harness.registry.install_archive_before_ack_close_pause();
    harness.release();
    tokio::time::timeout(Duration::from_secs(10), entered_turn_end)
        .await
        .expect("timed out waiting for Driver::on_result")
        .expect("turn_end pause sender dropped");

    let retiring_marker = harness.go.with_extension("retiring");
    let providers = harness.providers.clone();
    let archive_task = tokio::spawn(async move { providers.archive(Source::Claude, SESSION).await });

    // Wait until `ARCHIVE_ACK_TIMEOUT` (~1.5s) fires and enters the `None`
    // branch right before `ack_rx.close()`.
    tokio::time::timeout(Duration::from_secs(10), entered_before_close)
        .await
        .expect("timed out waiting for archive ack timeout branch")
        .expect("before_ack_close sender dropped");

    // Now release the driver: it closes the turn, pops `Cmd::Retire`, sends
    // `ack = Ok(())` into the still-open `ack_rx`, and closes stdin so the
    // fake CLI touches `${GO}.retiring` and exits.
    let _ = release_turn_end.send(());
    until("driver accepted Cmd::Retire and started retiring", || retiring_marker.exists()).await;

    // Release the detached archive task so `ack_rx.close()` + `try_recv()`
    // runs AFTER driver acceptance.
    let _ = release_before_close.send(());

    archive_task
        .await
        .expect("archive task join")
        .expect("archive must observe concurrent driver acceptance via try_recv() and finish archiving");
    assert!(
        !harness.registry.residents.lock().unwrap().contains_key(SESSION),
        "retired resident must be removed"
    );
    assert!(
        crate::sessions::claude::archive::is_claude_archived(&harness.registry.host.paths, SESSION),
        "archive marker must be written whenever the driver accepted retirement"
    );
}

#[tokio::test]
async fn finish_drops_abandoned_retire_and_does_not_reject_parked_deliver() {
    // Deterministically hit the M6 branch: a `Cmd::Retire { Archive }` whose
    // caller already abandoned (`ack` closed) sits in `self.rx` alongside a
    // concurrent `Cmd::Deliver` while `Driver::finish()` is tearing down a
    // non-retiring exit. `finish()` must drop the abandoned `Cmd::Retire`
    // without flipping `archive_requested = true`, so the parked `Deliver`
    // cold-resumes cleanly instead of being rejected with "being archived".
    let body = r#"
while IFS= read -r line; do
    printf '%s\n' "$line" >> "$LOG"
    printf '{"type":"result","subtype":"success","is_error":false,"result":"ok"}\n'
    exit 0
done
"#;
    let harness = Harness::build(
        &preamble(),
        body,
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption::default(),
    )
    .await;

    // Seed a transcript so cold-resume uses `--resume`.
    let project = crate::claude_roots::ClaudeRoots::of(&harness.registry.host.paths)
        .projects_dir(droppen_instance::paths::ClaudeRoot::Local)
        .join("-ws");
    std::fs::create_dir_all(&project).expect("project dir");
    std::fs::write(project.join(format!("{SESSION}.jsonl")), "{}\n").expect("seed transcript");

    let (entered_finish, release_finish) = harness.registry.install_finish_pause();
    harness.send("turn 1 then exit");
    tokio::time::timeout(Duration::from_secs(10), entered_finish)
        .await
        .expect("timed out waiting for Driver::finish pause")
        .expect("finish pause sender dropped");

    // Enqueue `Cmd::Retire { Archive }` inside the finish window, then abort
    // the archive caller so `ack_rx` closes BEFORE `finish()` drains `rx`.
    let sent_before = harness.registry.archive_retire_sent();
    let closed_before = harness.registry.archive_ack_closed();
    let dropped_before = harness.registry.retire_dropped_closed();
    let providers_arch = harness.providers.clone();
    let archive_task = tokio::spawn(async move { providers_arch.archive(Source::Claude, SESSION).await });
    until("abandoned Cmd::Retire queued in finish rx", || {
        harness.registry.archive_retire_sent() > sent_before
    })
    .await;
    archive_task.abort();
    let _ = archive_task.await;
    until("detached task closed ack_rx before finish drain", || {
        harness.registry.archive_ack_closed() > closed_before
    })
    .await;

    // Park a concurrent `Cmd::Deliver` in the same `self.rx`.
    let deliver_before = harness.registry.deliver_enqueued();
    let reg = harness.registry.clone();
    let providers_send = harness.providers.clone();
    let recipe = harness.recipe(Fingerprint::default());
    let send_task = tokio::spawn(async move {
        reg.deliver(providers_send.gate(), SESSION, Outbound::text("turn 2 across abandoned archive"), recipe)
            .await
    });
    until("concurrent Cmd::Deliver queued in finish rx", || {
        harness.registry.deliver_enqueued() > deliver_before
    })
    .await;

    // Release `finish()` to close and drain `rx`.
    let _ = release_finish.send(());

    send_task
        .await
        .expect("deliver task join")
        .expect("parked deliver must not be rejected as being archived by an abandoned Retire");
    assert!(
        harness.registry.retire_dropped_closed() > dropped_before,
        "Driver::finish must drop abandoned Cmd::Retire whose ack receiver is closed"
    );
    assert!(
        !crate::sessions::claude::archive::is_claude_archived(&harness.registry.host.paths, SESSION),
        "session must not be archived after abandoned archive caller disconnected"
    );
    until("replacement process delivered turn 2", || {
        harness
            .after()
            .iter()
            .any(|line| line.contains("turn 2 across abandoned archive"))
    })
    .await;
}
