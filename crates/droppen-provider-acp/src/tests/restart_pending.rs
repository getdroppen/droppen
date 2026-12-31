//! Restart recovery for waiting, preparing, and cold-starting ACP messages,
//! plus zero-false-positive verification across all normal/error/archive endings.

use droppen_provider::receipts::{Claim, Kind};
use droppen_sessions::delivery::ReceiptStatus;

use super::*;

fn server_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("server runtime")
}

fn claim_web_message(state: &AcpAlone, client_id: &str, session_id: &str) -> String {
    let receipts = state.providers.injections().host.receipts();
    let now = droppen_provider::receipts::now_ms();
    let qid = match receipts
        .claim(client_id, Kind::Message, Source::Acp, Some(session_id), now)
        .expect("claim")
    {
        Claim::Owned { qid } => qid,
        other => panic!("expected owned claim, got {other:?}"),
    };
    receipts.complete(client_id, r#"{"accepted":true,"queued":true}"#, Some(session_id), now);
    qid
}

fn claim_pending_message(state: &AcpAlone, client_id: &str, session_id: &str) -> String {
    let receipts = state.providers.injections().host.receipts();
    let now = droppen_provider::receipts::now_ms();
    match receipts
        .claim(client_id, Kind::Message, Source::Acp, Some(session_id), now)
        .expect("claim")
    {
        Claim::Owned { qid } => qid,
        other => panic!("expected owned claim, got {other:?}"),
    }
}

fn receipt_status(state: &AcpAlone, session_id: &str, client_id: &str) -> Option<ReceiptStatus> {
    let receipts = state.providers.injections().host.receipts();
    let lookup = receipts
        .lookup(Source::Acp, session_id, &[client_id.to_owned()], droppen_provider::receipts::now_ms())
        .expect("lookup");
    lookup.receipts.into_iter().find(|r| r.client_message_id == client_id).map(|r| r.status)
}

fn restart_notices(paths: &Paths, id: &str) -> Vec<String> {
    let file = acp_store(paths).dir().join("fake").join(format!("{id}.jsonl"));
    std::fs::read_to_string(&file)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|v| v["type"] == "error")
        .filter_map(|v| v["message"].as_str().map(str::to_owned))
        .filter(|m| m.contains("Droppen restarted"))
        .collect()
}

/// Shut down `rt` abruptly while `old` still holds handles (so drivers never
/// observe channel-close teardown), drop `old`, boot a fresh runtime over the
/// same `home`, and run `adopt_all`.
fn crash_and_restart(home: &Path, rt: tokio::runtime::Runtime, old: AcpAlone) -> (tokio::runtime::Runtime, AcpAlone) {
    rt.shutdown_timeout(Duration::from_secs(5));
    drop(old);
    let next_rt = server_runtime();
    let fresh = next_rt.block_on(async {
        let fresh = acp_alone(home);
        fresh.providers.adopt_all().await;
        fresh
    });
    (next_rt, fresh)
}

#[test]
fn acp_restart_with_two_waiting_messages_reports_and_fails_receipt_and_no_receipt() {
    let home = tempfile::tempdir().expect("tempdir");
    let rt = server_runtime();
    let web_client_id = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1";
    let (state, id, dir) = rt.block_on(async {
        let state = acp_alone(home.path());
        configure_fake(&state.paths, home.path(), "fake", "FAKE_AGENT_HOLD_WHILE=session/prompt=hold");
        let dir = workdirs(home.path(), &["work"]).remove(0);
        std::fs::write(dir.join("hold"), b"").expect("hold");

        let runs = acp_of(&state);
        let id = runs
            .acp_start(state.providers.gate(), "fake", &dir.to_string_lossy(), "in-flight turn", &SendOptions::default())
            .await
            .expect("started");
        until("first prompt sent", || was_sent(&dir, "session/prompt")).await;

        let web_qid = claim_web_message(&state, web_client_id, &id);
        let sent1 = runs
            .acp_send(
                state.providers.gate(),
                &id,
                "first queued web message",
                &SendOptions {
                    message_id: Some(web_qid),
                    ..SendOptions::default()
                },
            )
            .await
            .expect("queued 1");
        assert!(sent1.queued);

        // Cross-session / scheduled message has no row in client_messages.
        let sent2 = runs
            .acp_send(
                state.providers.gate(),
                &id,
                "second queued cross-session message",
                &SendOptions {
                    message_id: Some("peer-qid-2".into()),
                    ..SendOptions::default()
                },
            )
            .await
            .expect("queued 2");
        assert!(sent2.queued);
        assert_eq!(state.providers.injections().host.pending().all().len(), 2);
        (state, id, dir)
    });

    let (next_rt, after) = crash_and_restart(home.path(), rt, state);
    assert!(after.providers.injections().host.pending().all().is_empty());
    assert_eq!(receipt_status(&after, &id, web_client_id), Some(ReceiptStatus::Failed));
    let notices = restart_notices(&after.paths, &id);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("before 2 waiting messages were sent"), "{}", notices[0]);
    assert!(notices[0].contains("first queued web message"), "{}", notices[0]);
    assert!(notices[0].contains("second queued cross-session message"), "{}", notices[0]);
    assert_eq!(prompts(&dir).len(), 1, "waiting messages must not auto-rerun");
    next_rt.shutdown_timeout(Duration::from_secs(5));
}

#[test]
fn acp_restart_while_preparing_model_switch_warns_may_have_started() {
    let home = tempfile::tempdir().expect("tempdir");
    let rt = server_runtime();
    let web_client_id = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa2";
    let (state, id) = rt.block_on(async {
        let (state, id, dir) = one_turn(home.path(), "FAKE_AGENT_HOLD_WHILE=session/set_config_option=hold-cfg", "first", &SendOptions::default()).await;
        std::fs::write(dir.join("hold-cfg"), b"").expect("hold config");

        let web_qid = claim_web_message(&state, web_client_id, &id);
        let runs = acp_of(&state);
        runs.acp_send(
            state.providers.gate(),
            &id,
            "switch model message",
            &SendOptions {
                message_id: Some(web_qid),
                model: Some("openrouter:vendor/big".into()),
                ..SendOptions::default()
            },
        )
        .await
        .expect("accepted");
        until("set_config_option in flight", || was_sent(&dir, "session/set_config_option")).await;

        let pending = state.providers.injections().host.pending().all();
        assert_eq!(pending.len(), 1);
        assert!(pending[0].1.taken, "message popped for configure must be marked taken");
        (state, id)
    });

    let (next_rt, after) = crash_and_restart(home.path(), rt, state);
    assert!(after.providers.injections().host.pending().all().is_empty());
    assert_eq!(receipt_status(&after, &id, web_client_id), Some(ReceiptStatus::Failed));
    let notices = restart_notices(&after.paths, &id);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("while preparing a message to send"), "{}", notices[0]);
    assert!(notices[0].contains("may have already started"), "{}", notices[0]);
    assert!(notices[0].contains("switch model message"), "{}", notices[0]);
    next_rt.shutdown_timeout(Duration::from_secs(5));
}

#[test]
fn acp_restart_during_cold_start_session_load_reports_and_fails() {
    let home = tempfile::tempdir().expect("tempdir");
    let rt = server_runtime();
    let web_client_id = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa3";
    let (state, id) = rt.block_on(async {
        let (state, id, dir) = one_turn(home.path(), "", "initial", &SendOptions::default()).await;
        let runs = acp_of(&state);
        let patch = crate::agents::AcpAgentUpdate {
            name: None.into(),
            command: None.into(),
            args: None.into(),
            env: Some("FAKE_AGENT_HOLD=session/load=release-load".to_string()).into(),
        };
        runs.reconfigure_acp_agent(state.providers.gate(), "fake", &patch)
            .await
            .expect("reconfigured");
        until("idle agent exited", || runs.acp_handle(&id).is_some_and(|h| !h.alive())).await;

        let web_qid = claim_pending_message(&state, web_client_id, &id);
        let (runs_c, providers_c, id_c) = (runs.clone(), state.providers.clone(), id.clone());
        tokio::spawn(async move {
            let _ = runs_c
                .acp_send(
                    providers_c.gate(),
                    &id_c,
                    "cold start message during load",
                    &SendOptions {
                        message_id: Some(web_qid),
                        ..SendOptions::default()
                    },
                )
                .await;
        });
        until("session/load started", || was_sent(&dir, "session/load")).await;
        let pending = state.providers.injections().host.pending().all();
        assert_eq!(pending.len(), 1);
        assert!(!pending[0].1.taken);
        (state, id)
    });

    let (next_rt, after) = crash_and_restart(home.path(), rt, state);
    assert!(after.providers.injections().host.pending().all().is_empty());
    assert_eq!(receipt_status(&after, &id, web_client_id), Some(ReceiptStatus::Failed));
    let notices = restart_notices(&after.paths, &id);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("before 1 waiting message was sent"), "{}", notices[0]);
    assert!(notices[0].contains("cold start message during load"), "{}", notices[0]);
    next_rt.shutdown_timeout(Duration::from_secs(5));
}

#[test]
fn acp_restart_never_touches_archived_or_deleted_files_and_keeps_sent_receipts() {
    let home = tempfile::tempdir().expect("tempdir");
    let rt = server_runtime();
    let c_arch = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa4";
    let c_miss = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa5";
    let c_sent = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa6";
    let missing_id = "missing-acp-session";

    let (state, archived_id, sent_id, archived_path, active_path, archived_bytes_before) = rt.block_on(async {
        let (state, archived_id, _) = one_turn(home.path(), "", "archive me", &SendOptions::default()).await;
        let runs = acp_of(&state);
        runs.archive_acp(state.providers.gate(), &archived_id).await.expect("archived");

        let archived_path = acp_store(&state.paths).locate_agent_archived(&archived_id).await.expect("archived path").1;
        let active_path = acp_store(&state.paths).dir().join("fake").join(format!("{archived_id}.jsonl"));
        let archived_bytes_before = std::fs::read(&archived_path).expect("read archived");

        let q_arch = claim_web_message(&state, c_arch, &archived_id);
        state.providers.injections().host.pending().record(&q_arch, Source::Acp, &archived_id, "stale archived msg");

        let q_miss = claim_web_message(&state, c_miss, missing_id);
        state.providers.injections().host.pending().record(&q_miss, Source::Acp, missing_id, "stale deleted msg");

        let dir2 = workdirs(home.path(), &["work2"]).remove(0);
        let sent_id = runs
            .acp_start(state.providers.gate(), "fake", &dir2.to_string_lossy(), "sent session", &SendOptions::default())
            .await
            .expect("started 2");
        until("sent session idle", || runs.acp_handle(&sent_id).is_some_and(|h| !h.busy())).await;
        let q_sent = claim_web_message(&state, c_sent, &sent_id);
        state
            .providers
            .injections()
            .host
            .receipts()
            .mark(&q_sent, ReceiptStatus::Sent, &sent_id, droppen_provider::receipts::now_ms());
        state.providers.injections().host.pending().record(&q_sent, Source::Acp, &sent_id, "already delivered");
        (state, archived_id, sent_id, archived_path, active_path, archived_bytes_before)
    });

    let (next_rt, after) = crash_and_restart(home.path(), rt, state);
    assert!(after.providers.injections().host.pending().all().is_empty());
    assert_eq!(
        std::fs::read(&archived_path).expect("read archived after"),
        archived_bytes_before,
        "archived transcript must be byte-for-byte unchanged"
    );
    assert!(!active_path.exists(), "must never recreate an active transcript beside an archived one");
    assert!(next_rt.block_on(acp_store(&after.paths).locate_agent(missing_id)).is_none());
    assert_eq!(receipt_status(&after, &archived_id, c_arch), Some(ReceiptStatus::Failed));
    assert_eq!(receipt_status(&after, missing_id, c_miss), Some(ReceiptStatus::Failed));
    assert_eq!(receipt_status(&after, &sent_id, c_sent), Some(ReceiptStatus::Sent), "sent receipt must stay sent");
    assert!(restart_notices(&after.paths, &sent_id).is_empty());
    next_rt.shutdown_timeout(Duration::from_secs(5));
}

#[test]
fn acp_no_false_notices_after_all_clean_and_error_endings_with_positive_control() {
    let home = tempfile::tempdir().expect("tempdir");
    let rt = server_runtime();
    let (state, clean_ids, del_file, id_ctrl) = rt.block_on(async {
        let state = acp_alone(home.path());
        configure_fake(&state.paths, home.path(), "fake", "FAKE_AGENT_HOLD_WHILE=session/prompt=hold");
        let dirs = workdirs(home.path(), &["w-normal", "w-withdraw", "w-stop", "w-exit", "w-farch", "w-del", "w-ctrl"]);
        let runs = acp_of(&state);
        let gate = state.providers.gate();

        // 1. Normal completion.
        let id_normal = runs.acp_start(gate, "fake", &dirs[0].to_string_lossy(), "normal", &SendOptions::default()).await.expect("normal");
        until("normal idle", || runs.acp_handle(&id_normal).is_some_and(|h| !h.busy())).await;

        // 2. Withdraw queued message.
        std::fs::write(dirs[1].join("hold"), b"").expect("hold");
        let id_withdraw = runs.acp_start(gate, "fake", &dirs[1].to_string_lossy(), "busy", &SendOptions::default()).await.expect("withdraw");
        until("withdraw prompt", || was_sent(&dirs[1], "session/prompt")).await;
        runs.acp_send(gate, &id_withdraw, "drop me", &SendOptions { message_id: Some("q-wd".into()), ..SendOptions::default() }).await.expect("q");
        assert_eq!(runs.acp_queue_action(&id_withdraw, "q-wd", false).await, QueueOutcome::Done);
        std::fs::remove_file(dirs[1].join("hold")).expect("release");
        until("withdraw idle", || runs.acp_handle(&id_withdraw).is_some_and(|h| !h.busy())).await;

        // 3. Double-stop force kill with queued message.
        std::fs::write(dirs[2].join("hold"), b"").expect("hold");
        let id_stop = runs.acp_start(gate, "fake", &dirs[2].to_string_lossy(), "wait", &SendOptions::default()).await.expect("stop");
        until("stop prompt", || was_sent(&dirs[2], "session/prompt")).await;
        runs.acp_send(gate, &id_stop, "queued before double stop", &SendOptions { message_id: Some("q-stop".into()), ..SendOptions::default() }).await.expect("q");
        assert!(runs.acp_handle(&id_stop).unwrap().interrupt());
        assert!(runs.acp_handle(&id_stop).unwrap().interrupt());
        until("stop died", || runs.acp_handle(&id_stop).is_some_and(|h| !h.alive())).await;

        // 4. Agent exits mid-turn with queued message.
        let id_exit = runs.acp_start(gate, "fake", &dirs[3].to_string_lossy(), "background command", &SendOptions::default()).await.expect("exit");
        until("exit prompt", || was_sent(&dirs[3], "session/prompt")).await;
        runs.acp_send(gate, &id_exit, "queued before exit", &SendOptions { message_id: Some("q-exit".into()), ..SendOptions::default() }).await.expect("q");
        std::fs::write(dirs[3].join("agent-exits"), b"").expect("exit agent");
        until("exit died", || runs.acp_handle(&id_exit).is_some_and(|h| !h.alive())).await;

        // 5. Force archive (interrupt + drop queued + archive).
        std::fs::write(dirs[4].join("hold"), b"").expect("hold");
        let id_farch = runs.acp_start(gate, "fake", &dirs[4].to_string_lossy(), "wait", &SendOptions::default()).await.expect("farch");
        until("farch prompt", || was_sent(&dirs[4], "session/prompt")).await;
        runs.acp_send(gate, &id_farch, "queued before farch", &SendOptions { message_id: Some("q-fa".into()), ..SendOptions::default() }).await.expect("q");
        assert!(runs.acp_handle(&id_farch).unwrap().interrupt());
        assert_eq!(runs.acp_queue_action(&id_farch, "q-fa", false).await, QueueOutcome::Done);
        std::fs::remove_file(dirs[4].join("hold")).expect("release");
        until("farch idle", || runs.acp_handle(&id_farch).is_some_and(|h| !h.busy())).await;
        runs.archive_acp(gate, &id_farch).await.expect("archived");

        // 6. Deleted transcript after clean turn.
        let id_del = runs.acp_start(gate, "fake", &dirs[5].to_string_lossy(), "delete me", &SendOptions::default()).await.expect("del");
        until("del idle", || runs.acp_handle(&id_del).is_some_and(|h| !h.busy())).await;
        let del_file = acp_store(&state.paths).locate_agent(&id_del).await.expect("del file").1;
        std::fs::remove_file(&del_file).expect("delete transcript");

        assert!(state.providers.injections().host.pending().all().is_empty(), "all settled paths must leave 0 pending rows");

        // Positive control: one session with a waiting message that MUST produce a restart notice.
        std::fs::write(dirs[6].join("hold"), b"").expect("hold");
        let id_ctrl = runs.acp_start(gate, "fake", &dirs[6].to_string_lossy(), "busy ctrl", &SendOptions::default()).await.expect("ctrl");
        until("ctrl prompt", || was_sent(&dirs[6], "session/prompt")).await;
        runs.acp_send(gate, &id_ctrl, "control waiting message", &SendOptions::default()).await.expect("ctrl q");

        (state, vec![id_normal, id_withdraw, id_stop, id_exit], del_file, id_ctrl)
    });

    let (next_rt, after) = crash_and_restart(home.path(), rt, state);
    assert!(after.providers.injections().host.pending().all().is_empty());
    for clean_id in &clean_ids {
        assert!(restart_notices(&after.paths, clean_id).is_empty(), "unexpected restart notice for {clean_id}");
    }
    assert!(!del_file.exists(), "deleted transcript must stay deleted");
    let ctrl_notices = restart_notices(&after.paths, &id_ctrl);
    assert_eq!(ctrl_notices.len(), 1, "positive control must produce restart notice: {ctrl_notices:?}");
    assert!(ctrl_notices[0].contains("control waiting message"), "{}", ctrl_notices[0]);
    next_rt.shutdown_timeout(Duration::from_secs(5));
}
