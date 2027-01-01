//! Restart recovery for waiting, preparing, and cold-starting ACP messages,
//! plus zero-false-positive verification across all normal/error/archive endings.

use droppen_provider::receipts::{Claim, Kind, StoredReceipt};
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
        .filter(|m| m.contains("After a restart, Droppen found"))
        .collect()
}

async fn send(state: &AcpAlone, id: &str, text: &str, options: &SendOptions) -> Result<droppen_provider::Sent, droppen_provider::InjectError> {
    state.providers.send_to_session(Source::Acp, id, None, text, options).await
}

/// Shut down `rt` abruptly while `old` still holds handles, drop `old`, boot a
/// fresh runtime over the same `home`, and run `adopt_all`.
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
            .acp_start(
                state.providers.gate(),
                "fake",
                &dir.to_string_lossy(),
                "in-flight turn",
                &SendOptions::default(),
            )
            .await
            .expect("started");
        until("first prompt sent", || was_sent(&dir, "session/prompt")).await;

        let web_qid = claim_web_message(&state, web_client_id, &id);
        let sent1 = send(
            &state,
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

        let sent2 = send(
            &state,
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
    assert!(notices[0].contains("found 2 messages that were never sent"), "{}", notices[0]);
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
        let (state, id, dir) = one_turn(
            home.path(),
            "FAKE_AGENT_HOLD_WHILE=session/set_config_option=hold-cfg",
            "first",
            &SendOptions::default(),
        )
        .await;
        std::fs::write(dir.join("hold-cfg"), b"").expect("hold config");

        let web_qid = claim_web_message(&state, web_client_id, &id);
        send(
            &state,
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
    assert!(notices[0].contains("found 1 message that may have already started"), "{}", notices[0]);
    assert!(notices[0].contains("may have already started"), "{}", notices[0]);
    assert!(notices[0].contains("switch model message"), "{}", notices[0]);
    next_rt.shutdown_timeout(Duration::from_secs(5));
}

#[test]
fn acp_new_session_first_message_is_recorded_until_sent() {
    let home = tempfile::tempdir().expect("tempdir");
    let rt = server_runtime();
    let (state, id) = rt.block_on(async {
        let state = acp_alone(home.path());
        configure_fake(
            &state.paths,
            home.path(),
            "fake",
            "FAKE_AGENT_HOLD_WHILE=session/set_config_option=hold-cfg",
        );
        let dir = workdirs(home.path(), &["w-new"]).remove(0);
        std::fs::write(dir.join("hold-cfg"), b"").expect("hold cfg");
        let id = state
            .providers
            .start_new_session(
                Source::Acp,
                &dir.to_string_lossy(),
                "brand new acp first message",
                &SendOptions {
                    acp_agent: Some("fake".into()),
                    model: Some("openrouter:vendor/big".into()),
                    ..SendOptions::default()
                },
            )
            .await
            .expect("started");
        until("set_config_option in flight", || was_sent(&dir, "session/set_config_option")).await;
        let pending = state.providers.injections().host.pending().all();
        assert_eq!(pending.len(), 1, "new session first message must be recorded by driver");
        assert!(pending[0].1.taken);
        (state, id)
    });

    let (next_rt, after) = crash_and_restart(home.path(), rt, state);
    assert!(after.providers.injections().host.pending().all().is_empty());
    let notices = restart_notices(&after.paths, &id);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("brand new acp first message"), "{}", notices[0]);
    next_rt.shutdown_timeout(Duration::from_secs(5));
}

#[test]
fn acp_restart_during_cold_start_with_four_waiting_reports_all_and_allows_same_id_retry() {
    let home = tempfile::tempdir().expect("tempdir");
    let rt = server_runtime();
    let c1 = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa3";
    let c2 = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaab1";
    let c3 = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaab2";
    let (state, id, dir, q1) = rt.block_on(async {
        let (state, id, dir) = one_turn(home.path(), "", "initial", &SendOptions::default()).await;
        let runs = acp_of(&state);
        let patch = crate::agents::AcpAgentUpdate {
            name: None.into(),
            command: None.into(),
            args: None.into(),
            env: Some("FAKE_AGENT_HOLD_WHILE=session/load=hold-load".to_string()).into(),
        };
        runs.reconfigure_acp_agent(state.providers.gate(), "fake", &patch)
            .await
            .expect("reconfigured");
        until("idle agent exited", || runs.acp_handle(&id).is_some_and(|h| !h.alive())).await;
        std::fs::write(dir.join("hold-load"), b"").expect("hold load");

        let q1 = claim_pending_message(&state, c1, &id);
        let q2 = claim_pending_message(&state, c2, &id);
        let q3 = claim_pending_message(&state, c3, &id);
        let msgs = [
            (Some(q1.clone()), "cold web one"),
            (Some(q2), "cold web two"),
            (Some(q3), "cold web three"),
            (None, "cold peer four"),
        ];
        for (idx, (qid, text)) in msgs.into_iter().enumerate() {
            let (providers, id_c) = (state.providers.clone(), id.clone());
            tokio::spawn(async move {
                let _ = providers
                    .send_to_session(
                        Source::Acp,
                        &id_c,
                        None,
                        text,
                        &SendOptions {
                            message_id: qid,
                            ..SendOptions::default()
                        },
                    )
                    .await;
            });
            if idx == 0 {
                until("session/load started", || was_sent(&dir, "session/load")).await;
            }
        }
        until("all 4 pending recorded", || state.providers.injections().host.pending().all().len() == 4).await;
        (state, id, dir, q1)
    });

    // Crash while `hold-load` is still in place so the old agent cannot finish
    // `session/load` and pop the first waiting message before shutdown.
    let (next_rt, after) = crash_and_restart(home.path(), rt, state);
    std::fs::remove_file(dir.join("hold-load")).expect("release load");
    assert!(after.providers.injections().host.pending().all().is_empty());
    let notices = restart_notices(&after.paths, &id);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("found 4 messages that were never sent"), "{}", notices[0]);
    for text in ["cold web one", "cold web two", "cold web three", "cold peer four"] {
        assert!(notices[0].contains(text), "missing {text:?} in {}", notices[0]);
    }
    // Unanswered `pending` claims stay untouched so lookup marks them unknown and
    // retrying with the same clientMessageId takes over and really runs.
    let receipts = after.providers.injections().host.receipts();
    let lookup = receipts
        .lookup(Source::Acp, &id, &[c1.into(), c2.into(), c3.into()], droppen_provider::receipts::now_ms())
        .expect("lookup");
    assert!(
        lookup.receipts.is_empty(),
        "pending claims must not flip to failed: {:?}",
        lookup.receipts
    );
    assert_eq!(lookup.unknown.len(), 3, "pending claims stay unknown: {:?}", lookup.unknown);

    next_rt.block_on(async {
        let now = droppen_provider::receipts::now_ms();
        let flight = match receipts.claim(c1, Kind::Message, Source::Acp, Some(&id), now).expect("claim") {
            Claim::InFlight(f) => f,
            other => panic!("expected stale in-flight claim, got {other:?}"),
        };
        assert!(flight.stale && flight.status == "pending");
        assert!(receipts.take_over(c1, flight.created_ms, now).expect("take_over"));
        send(
            &after,
            &id,
            "cold web one",
            &SendOptions {
                message_id: Some(q1.clone()),
                ..SendOptions::default()
            },
        )
        .await
        .expect("retry succeeded");
        until("retried prompt ran", || prompts(&dir).iter().any(|p| p == "cold web one")).await;
        until("retried idle", || acp_of(&after).acp_handle(&id).is_some_and(|h| !h.busy())).await;
        assert_eq!(receipts.stored_status(&q1), Some(StoredReceipt::Sent));
        assert!(after.providers.injections().host.pending().all().is_empty());
    });
    next_rt.shutdown_timeout(Duration::from_secs(5));
}

#[test]
fn acp_load_exit_once_retry_leaves_sent_receipt_and_zero_pending() {
    let home = tempfile::tempdir().expect("tempdir");
    let rt = server_runtime();
    let (state, id, qid) = rt.block_on(async {
        let (state, id, dir) = one_turn(home.path(), "", "initial", &SendOptions::default()).await;
        let runs = acp_of(&state);
        let patch = crate::agents::AcpAgentUpdate {
            name: None.into(),
            command: None.into(),
            args: None.into(),
            env: Some("FAKE_AGENT_EXTRA_MODES=default".to_string()).into(),
        };
        runs.reconfigure_acp_agent(state.providers.gate(), "fake", &patch)
            .await
            .expect("reconfigured");
        until("idle exited", || runs.acp_handle(&id).is_some_and(|h| !h.alive())).await;

        let mut verified_qid = None;
        for attempt in 0..24u8 {
            std::fs::write(dir.join("exit-after-load-once"), b"").expect("exit once");
            let client_id = format!("aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaab{attempt:02x}");
            let qid = claim_pending_message(&state, &client_id, &id);
            let opts = SendOptions {
                message_id: Some(qid.clone()),
                ..SendOptions::default()
            };
            let text = format!("retry after load exit {attempt}");
            if send(&state, &id, &text, &opts).await.is_err() {
                assert!(
                    state.providers.injections().host.pending().all().is_empty(),
                    "failed attempt clears pending"
                );
                assert_ne!(
                    state.providers.injections().host.receipts().stored_status(&qid),
                    Some(StoredReceipt::Failed),
                    "failed cold load must not stick receipt in failed"
                );
                send(&state, &id, &text, &opts).await.expect("second attempt succeeds");
                until("prompt ran", || prompts(&dir).iter().any(|p| p == &text)).await;
                until("idle", || runs.acp_handle(&id).is_some_and(|h| !h.busy())).await;
                assert_eq!(
                    state.providers.injections().host.receipts().stored_status(&qid),
                    Some(StoredReceipt::Sent)
                );
                assert!(state.providers.injections().host.pending().all().is_empty());
                verified_qid = Some(qid);
                break;
            }
            until("dead agent settled", || runs.acp_handle(&id).is_some_and(|h| !h.alive())).await;
        }
        let qid = verified_qid.expect("hit Event::Closed before Cmd::Deliver within 24 attempts");
        (state, id, qid)
    });

    let (next_rt, after) = crash_and_restart(home.path(), rt, state);
    assert_eq!(
        after.providers.injections().host.receipts().stored_status(&qid),
        Some(StoredReceipt::Sent)
    );
    assert!(after.providers.injections().host.pending().all().is_empty());
    assert!(restart_notices(&after.paths, &id).is_empty());
    next_rt.shutdown_timeout(Duration::from_secs(5));
}

#[test]
fn acp_cold_start_caller_disconnect_still_finishes_and_clears_pending() {
    let home = tempfile::tempdir().expect("tempdir");
    let rt = server_runtime();
    let client_id = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaab4";
    let (state, id, qid) = rt.block_on(async {
        let (state, id, dir) = one_turn(home.path(), "", "initial", &SendOptions::default()).await;
        let runs = acp_of(&state);
        let patch = crate::agents::AcpAgentUpdate {
            name: None.into(),
            command: None.into(),
            args: None.into(),
            env: Some("FAKE_AGENT_HOLD_WHILE=session/load=hold-load".to_string()).into(),
        };
        runs.reconfigure_acp_agent(state.providers.gate(), "fake", &patch)
            .await
            .expect("reconfigured");
        until("idle exited", || runs.acp_handle(&id).is_some_and(|h| !h.alive())).await;
        std::fs::write(dir.join("hold-load"), b"").expect("hold load");

        let qid = claim_pending_message(&state, client_id, &id);
        let (providers, id_c, qid_c) = (state.providers.clone(), id.clone(), qid.clone());
        let caller = tokio::spawn(async move {
            let _ = providers
                .send_to_session(
                    Source::Acp,
                    &id_c,
                    None,
                    "caller disconnected mid load",
                    &SendOptions {
                        message_id: Some(qid_c),
                        ..SendOptions::default()
                    },
                )
                .await;
        });
        until("session/load started", || was_sent(&dir, "session/load")).await;
        caller.abort();
        assert!(caller.await.expect_err("aborted").is_cancelled());

        std::fs::remove_file(dir.join("hold-load")).expect("release load");
        until("detached send ran", || prompts(&dir).iter().any(|p| p == "caller disconnected mid load")).await;
        until("idle", || runs.acp_handle(&id).is_some_and(|h| !h.busy())).await;
        assert_eq!(
            state.providers.injections().host.receipts().stored_status(&qid),
            Some(StoredReceipt::Sent)
        );
        assert!(state.providers.injections().host.pending().all().is_empty());
        (state, id, qid)
    });

    let (next_rt, after) = crash_and_restart(home.path(), rt, state);
    assert_eq!(
        after.providers.injections().host.receipts().stored_status(&qid),
        Some(StoredReceipt::Sent)
    );
    assert!(restart_notices(&after.paths, &id).is_empty());
    next_rt.shutdown_timeout(Duration::from_secs(5));
}

#[test]
fn acp_reopen_failure_and_refused_send_leave_zero_pending_and_no_false_notice() {
    let home = tempfile::tempdir().expect("tempdir");
    let rt = server_runtime();
    let (state, id_load_err, id_archived) = rt.block_on(async {
        let state = acp_alone(home.path());
        configure_fake(&state.paths, home.path(), "fake", "");
        let dirs = workdirs(home.path(), &["w-load-err", "w-arch"]);
        let runs = acp_of(&state);
        let gate = state.providers.gate();

        let id_load_err = runs
            .acp_start(gate, "fake", &dirs[0].to_string_lossy(), "init", &SendOptions::default())
            .await
            .expect("start 1");
        until("s1 idle", || runs.acp_handle(&id_load_err).is_some_and(|h| !h.busy())).await;
        let id_archived = runs
            .acp_start(gate, "fake", &dirs[1].to_string_lossy(), "init", &SendOptions::default())
            .await
            .expect("start 2");
        until("s2 idle", || runs.acp_handle(&id_archived).is_some_and(|h| !h.busy())).await;
        runs.archive_acp(gate, &id_archived).await.expect("archived");

        let patch = crate::agents::AcpAgentUpdate {
            name: None.into(),
            command: None.into(),
            args: None.into(),
            env: Some("FAKE_AGENT_EXTRA_MODES=default".to_string()).into(),
        };
        runs.reconfigure_acp_agent(gate, "fake", &patch).await.expect("reconfig");
        until("s1 exited", || runs.acp_handle(&id_load_err).is_some_and(|h| !h.alive())).await;

        std::fs::write(dirs[0].join("fail-load"), b"").expect("fail load");
        assert!(send(&state, &id_load_err, "reopen fails", &SendOptions::default()).await.is_err());
        assert!(send(&state, &id_archived, "refused archived", &SendOptions::default()).await.is_err());
        assert!(send(&state, "missing-session", "refused missing", &SendOptions::default()).await.is_err());
        assert!(state.providers.injections().host.pending().all().is_empty());
        (state, id_load_err, id_archived)
    });

    let (next_rt, after) = crash_and_restart(home.path(), rt, state);
    assert!(after.providers.injections().host.pending().all().is_empty());
    assert!(restart_notices(&after.paths, &id_load_err).is_empty());
    assert!(restart_notices(&after.paths, &id_archived).is_empty());
    next_rt.shutdown_timeout(Duration::from_secs(5));
}

#[test]
fn acp_restart_readonly_retains_row_and_truncated_line_prepends_newline() {
    let home = tempfile::tempdir().expect("tempdir");
    let rt = server_runtime();
    let c_trunc = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaab5";
    let c_ro = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaab6";
    let (state, id_trunc, id_ro, ro_file, ro_blocks_write) = rt.block_on(async {
        let state = acp_alone(home.path());
        configure_fake(&state.paths, home.path(), "fake", "");
        let dirs = workdirs(home.path(), &["w-trunc", "w-ro"]);
        let runs = acp_of(&state);
        let gate = state.providers.gate();

        let id_trunc = runs
            .acp_start(gate, "fake", &dirs[0].to_string_lossy(), "init", &SendOptions::default())
            .await
            .expect("t");
        until("trunc idle", || runs.acp_handle(&id_trunc).is_some_and(|h| !h.busy())).await;
        let trunc_file = acp_store(&state.paths).locate_agent(&id_trunc).await.expect("trunc file").1;
        let mut raw = std::fs::read(&trunc_file).expect("read");
        raw.extend_from_slice(br#"{"type":"assistant","text":"cut off without newline"#);
        std::fs::write(&trunc_file, raw).expect("write truncated");
        let q_trunc = claim_web_message(&state, c_trunc, &id_trunc);
        state
            .providers
            .injections()
            .host
            .note_waiting(Source::Acp, &id_trunc, &q_trunc, "after truncated line");

        let id_ro = runs
            .acp_start(gate, "fake", &dirs[1].to_string_lossy(), "init", &SendOptions::default())
            .await
            .expect("ro");
        until("ro idle", || runs.acp_handle(&id_ro).is_some_and(|h| !h.busy())).await;
        let ro_file = acp_store(&state.paths).locate_agent(&id_ro).await.expect("ro file").1;
        let mut perms = std::fs::metadata(&ro_file).expect("meta").permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&ro_file, perms).expect("chmod ro");
        let ro_blocks_write = std::fs::OpenOptions::new().append(true).open(&ro_file).is_err();
        if ro_blocks_write {
            let q_ro = claim_web_message(&state, c_ro, &id_ro);
            state
                .providers
                .injections()
                .host
                .note_waiting(Source::Acp, &id_ro, &q_ro, "while readonly");
        }
        (state, id_trunc, id_ro, ro_file, ro_blocks_write)
    });

    let (next_rt, after) = crash_and_restart(home.path(), rt, state);
    let trunc_notices = restart_notices(&after.paths, &id_trunc);
    assert_eq!(trunc_notices.len(), 1, "leading newline must keep notice valid JSON: {trunc_notices:?}");
    assert!(trunc_notices[0].contains("after truncated line"), "{}", trunc_notices[0]);
    assert_eq!(receipt_status(&after, &id_trunc, c_trunc), Some(ReceiptStatus::Failed));

    if ro_blocks_write {
        assert_eq!(after.providers.injections().host.pending().all().len(), 1, "read-only failure keeps row");
        assert_eq!(receipt_status(&after, &id_ro, c_ro), Some(ReceiptStatus::Queued));
        assert!(restart_notices(&after.paths, &id_ro).is_empty());

        let mut perms = std::fs::metadata(&ro_file).expect("meta").permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        std::fs::set_permissions(&ro_file, perms).expect("chmod rw");
        let (third_rt, third) = crash_and_restart(home.path(), next_rt, after);
        assert!(third.providers.injections().host.pending().all().is_empty());
        assert_eq!(receipt_status(&third, &id_ro, c_ro), Some(ReceiptStatus::Failed));
        assert_eq!(restart_notices(&third.paths, &id_ro).len(), 1);
        third_rt.shutdown_timeout(Duration::from_secs(5));
    } else {
        next_rt.shutdown_timeout(Duration::from_secs(5));
    }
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

        let archived_path = acp_store(&state.paths)
            .locate_agent_archived(&archived_id)
            .await
            .expect("archived path")
            .1;
        let active_path = acp_store(&state.paths).dir().join("fake").join(format!("{archived_id}.jsonl"));
        let archived_bytes_before = std::fs::read(&archived_path).expect("read archived");

        let q_arch = claim_web_message(&state, c_arch, &archived_id);
        state
            .providers
            .injections()
            .host
            .note_waiting(Source::Acp, &archived_id, &q_arch, "stale archived msg");

        let q_miss = claim_web_message(&state, c_miss, missing_id);
        state
            .providers
            .injections()
            .host
            .note_waiting(Source::Acp, missing_id, &q_miss, "stale deleted msg");

        let dir2 = workdirs(home.path(), &["work2"]).remove(0);
        let sent_id = runs
            .acp_start(
                state.providers.gate(),
                "fake",
                &dir2.to_string_lossy(),
                "sent session",
                &SendOptions::default(),
            )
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
        state
            .providers
            .injections()
            .host
            .note_waiting(Source::Acp, &sent_id, &q_sent, "already delivered");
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
    assert_eq!(
        receipt_status(&after, &sent_id, c_sent),
        Some(ReceiptStatus::Sent),
        "sent receipt must stay sent"
    );
    let sent_notices = restart_notices(&after.paths, &sent_id);
    assert_eq!(
        sent_notices.len(),
        1,
        "leftover sent row must be reported as may have started: {sent_notices:?}"
    );
    assert!(
        sent_notices[0].contains("found 1 message that may have already started"),
        "{}",
        sent_notices[0]
    );
    assert!(sent_notices[0].contains("already delivered"), "{}", sent_notices[0]);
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

        let id_normal = runs
            .acp_start(gate, "fake", &dirs[0].to_string_lossy(), "normal", &SendOptions::default())
            .await
            .expect("normal");
        until("normal idle", || runs.acp_handle(&id_normal).is_some_and(|h| !h.busy())).await;

        std::fs::write(dirs[1].join("hold"), b"").expect("hold");
        let id_withdraw = runs
            .acp_start(gate, "fake", &dirs[1].to_string_lossy(), "busy", &SendOptions::default())
            .await
            .expect("withdraw");
        until("withdraw prompt", || was_sent(&dirs[1], "session/prompt")).await;
        send(
            &state,
            &id_withdraw,
            "drop me",
            &SendOptions {
                message_id: Some("q-wd".into()),
                ..SendOptions::default()
            },
        )
        .await
        .expect("q");
        assert_eq!(runs.acp_queue_action(&id_withdraw, "q-wd", false).await, QueueOutcome::Done);
        std::fs::remove_file(dirs[1].join("hold")).expect("release");
        until("withdraw idle", || runs.acp_handle(&id_withdraw).is_some_and(|h| !h.busy())).await;

        std::fs::write(dirs[2].join("hold"), b"").expect("hold");
        let id_stop = runs
            .acp_start(gate, "fake", &dirs[2].to_string_lossy(), "wait", &SendOptions::default())
            .await
            .expect("stop");
        until("stop prompt", || was_sent(&dirs[2], "session/prompt")).await;
        send(
            &state,
            &id_stop,
            "queued before double stop",
            &SendOptions {
                message_id: Some("q-stop".into()),
                ..SendOptions::default()
            },
        )
        .await
        .expect("q");
        assert!(runs.acp_handle(&id_stop).unwrap().interrupt());
        assert!(runs.acp_handle(&id_stop).unwrap().interrupt());
        until("stop died", || runs.acp_handle(&id_stop).is_some_and(|h| !h.alive())).await;

        let id_exit = runs
            .acp_start(gate, "fake", &dirs[3].to_string_lossy(), "background command", &SendOptions::default())
            .await
            .expect("exit");
        until("exit prompt", || was_sent(&dirs[3], "session/prompt")).await;
        send(
            &state,
            &id_exit,
            "queued before exit",
            &SendOptions {
                message_id: Some("q-exit".into()),
                ..SendOptions::default()
            },
        )
        .await
        .expect("q");
        std::fs::write(dirs[3].join("agent-exits"), b"").expect("exit agent");
        until("exit died", || runs.acp_handle(&id_exit).is_some_and(|h| !h.alive())).await;

        std::fs::write(dirs[4].join("hold"), b"").expect("hold");
        let id_farch = runs
            .acp_start(gate, "fake", &dirs[4].to_string_lossy(), "wait", &SendOptions::default())
            .await
            .expect("farch");
        until("farch prompt", || was_sent(&dirs[4], "session/prompt")).await;
        send(
            &state,
            &id_farch,
            "queued before farch",
            &SendOptions {
                message_id: Some("q-fa".into()),
                ..SendOptions::default()
            },
        )
        .await
        .expect("q");
        assert!(runs.acp_handle(&id_farch).unwrap().interrupt());
        assert_eq!(runs.acp_queue_action(&id_farch, "q-fa", false).await, QueueOutcome::Done);
        std::fs::remove_file(dirs[4].join("hold")).expect("release");
        until("farch idle", || runs.acp_handle(&id_farch).is_some_and(|h| !h.busy())).await;
        runs.archive_acp(gate, &id_farch).await.expect("archived");

        let id_del = runs
            .acp_start(gate, "fake", &dirs[5].to_string_lossy(), "delete me", &SendOptions::default())
            .await
            .expect("del");
        until("del idle", || runs.acp_handle(&id_del).is_some_and(|h| !h.busy())).await;
        let del_file = acp_store(&state.paths).locate_agent(&id_del).await.expect("del file").1;
        std::fs::remove_file(&del_file).expect("delete transcript");

        assert!(
            state.providers.injections().host.pending().all().is_empty(),
            "all settled paths must leave 0 pending rows"
        );

        std::fs::write(dirs[6].join("hold"), b"").expect("hold");
        let id_ctrl = runs
            .acp_start(gate, "fake", &dirs[6].to_string_lossy(), "busy ctrl", &SendOptions::default())
            .await
            .expect("ctrl");
        until("ctrl prompt", || was_sent(&dirs[6], "session/prompt")).await;
        send(&state, &id_ctrl, "control waiting message", &SendOptions::default())
            .await
            .expect("ctrl q");

        (state, vec![id_normal, id_withdraw, id_stop, id_exit], del_file, id_ctrl)
    });

    let (next_rt, after) = crash_and_restart(home.path(), rt, state);
    assert!(after.providers.injections().host.pending().all().is_empty());
    for clean_id in &clean_ids {
        assert!(
            restart_notices(&after.paths, clean_id).is_empty(),
            "unexpected restart notice for {clean_id}"
        );
    }
    assert!(!del_file.exists(), "deleted transcript must stay deleted");
    let ctrl_notices = restart_notices(&after.paths, &id_ctrl);
    assert_eq!(ctrl_notices.len(), 1, "positive control must produce restart notice: {ctrl_notices:?}");
    assert!(ctrl_notices[0].contains("control waiting message"), "{}", ctrl_notices[0]);
    next_rt.shutdown_timeout(Duration::from_secs(5));
}

#[test]
fn acp_transcript_append_failure_retains_pending_row_and_reports_after_restart() {
    let home = tempfile::tempdir().expect("tempdir");
    let rt = server_runtime();
    let c_prep = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaac1";
    let c_prompt = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaac2";
    let c_wait = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaac3";
    let (state, id) = rt.block_on(async {
        let state = acp_alone(home.path());
        configure_fake(
            &state.paths,
            home.path(),
            "fake",
            "FAKE_AGENT_HOLD_WHILE=session/prompt=hold,session/set_config_option=hold-cfg",
        );
        let dir = workdirs(home.path(), &["w-l1"]).remove(0);
        std::fs::write(dir.join("hold"), b"").expect("hold");
        std::fs::write(dir.join("hold-cfg"), b"").expect("hold cfg");
        let runs = acp_of(&state);
        let id = runs
            .acp_start(state.providers.gate(), "fake", &dir.to_string_lossy(), "initial", &SendOptions::default())
            .await
            .expect("started");
        until("initial prompt in flight", || was_sent(&dir, "session/prompt")).await;

        let q_prep = claim_web_message(&state, c_prep, &id);
        let sent_prep = send(
            &state,
            &id,
            "acp preparing on crash",
            &SendOptions {
                message_id: Some(q_prep.clone()),
                model: Some("openrouter:vendor/big".into()),
                ..SendOptions::default()
            },
        )
        .await
        .expect("prep sent");
        assert!(sent_prep.queued);

        let q_prompt = claim_web_message(&state, c_prompt, &id);
        let sent_prompt = send(
            &state,
            &id,
            "acp prompt hits dead agent",
            &SendOptions {
                message_id: Some(q_prompt.clone()),
                ..SendOptions::default()
            },
        )
        .await
        .expect("prompt sent");
        assert!(sent_prompt.queued);

        let q_wait = claim_web_message(&state, c_wait, &id);
        let sent_wait = send(
            &state,
            &id,
            "acp queued behind dead prompt",
            &SendOptions {
                message_id: Some(q_wait.clone()),
                ..SendOptions::default()
            },
        )
        .await
        .expect("wait sent");
        assert!(sent_wait.queued);

        std::fs::remove_file(dir.join("hold")).expect("release initial turn");
        until("set_config_option asked", || was_sent(&dir, "session/set_config_option")).await;

        let transcript_path = acp_store(&state.paths).locate_agent(&id).await.expect("transcript").1;
        let (r1, rel1) = droppen_acp::testing::intercept_append(&transcript_path, "error");
        let (r2, rel2) = droppen_acp::testing::intercept_append(&transcript_path, "error");

        let pid = std::fs::read_to_string(dir.join("agent-calls.jsonl"))
            .expect("calls")
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .filter_map(|v| v["pid"].as_i64())
            .next_back()
            .expect("agent pid") as libc::pid_t;
        // SAFETY: `pid` is the fake ACP child spawned by this test.
        unsafe {
            libc::kill(pid, libc::SIGKILL);
        }

        // First error append: `Unset::Refused` on the preparing message.
        tokio::time::timeout(Duration::from_secs(10), r1)
            .await
            .expect("reached configure error append")
            .expect("intercept 1 open");
        assert_eq!(
            receipt_status(&state, &id, c_prep),
            Some(ReceiptStatus::Queued),
            "preparing receipt must not be marked failed before transcript error is written"
        );
        let mid1: Vec<String> = state.providers.injections().host.pending().all().into_iter().map(|(q, _)| q).collect();
        assert!(mid1.contains(&q_prep), "preparing row must remain before append finishes: {mid1:?}");
        rel1.send(false).expect("release 1");

        // Second error append: `died` after `conn.prompt` fails on `q_prompt`, with `q_wait` still queued.
        tokio::time::timeout(Duration::from_secs(10), r2)
            .await
            .expect("reached died error append")
            .expect("intercept 2 open");
        assert_eq!(
            receipt_status(&state, &id, c_prompt),
            Some(ReceiptStatus::Queued),
            "failed-prompt receipt must not be marked failed before died writes transcript error"
        );
        assert_eq!(
            receipt_status(&state, &id, c_wait),
            Some(ReceiptStatus::Queued),
            "queued receipt must not be marked failed before died writes transcript error"
        );
        let mid2: Vec<String> = state.providers.injections().host.pending().all().into_iter().map(|(q, _)| q).collect();
        assert!(mid2.contains(&q_prompt), "prompt row must remain before append finishes: {mid2:?}");
        assert!(mid2.contains(&q_wait), "queued row must remain before append finishes: {mid2:?}");
        rel2.send(false).expect("release 2");

        until("driver exited", || runs.acp_handle(&id).is_some_and(|h| !h.alive())).await;

        assert_eq!(receipt_status(&state, &id, c_prep), Some(ReceiptStatus::Failed));
        assert_eq!(receipt_status(&state, &id, c_prompt), Some(ReceiptStatus::Failed));
        assert_eq!(receipt_status(&state, &id, c_wait), Some(ReceiptStatus::Failed));
        let left_ids: Vec<String> = state.providers.injections().host.pending().all().into_iter().map(|(q, _)| q).collect();
        assert!(
            left_ids.contains(&q_prep),
            "failed append must retain preparing pending row: {left_ids:?}"
        );
        assert!(
            left_ids.contains(&q_prompt),
            "failed append must retain failed-prompt pending row: {left_ids:?}"
        );
        assert!(left_ids.contains(&q_wait), "failed append must retain queued pending row: {left_ids:?}");

        (state, id)
    });

    let (next_rt, after) = crash_and_restart(home.path(), rt, state);
    assert!(after.providers.injections().host.pending().all().is_empty());
    assert_eq!(receipt_status(&after, &id, c_prep), Some(ReceiptStatus::Failed));
    assert_eq!(receipt_status(&after, &id, c_prompt), Some(ReceiptStatus::Failed));
    assert_eq!(receipt_status(&after, &id, c_wait), Some(ReceiptStatus::Failed));
    let notices = restart_notices(&after.paths, &id);
    assert_eq!(notices.len(), 1, "startup recovery must report untold failed rows: {notices:?}");
    assert!(notices[0].contains("found 2 messages that may have already started"), "{}", notices[0]);
    assert!(notices[0].contains("acp preparing on crash"), "{}", notices[0]);
    assert!(notices[0].contains("acp prompt hits dead agent"), "{}", notices[0]);
    assert!(notices[0].contains("found 1 message that was never sent"), "{}", notices[0]);
    assert!(notices[0].contains("acp queued behind dead prompt"), "{}", notices[0]);
    next_rt.shutdown_timeout(Duration::from_secs(5));
}

#[test]
fn acp_user_append_failure_retains_pending_row_and_reports_may_have_started_after_restart() {
    let home = tempfile::tempdir().expect("tempdir");
    let rt = server_runtime();
    let client_id = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaad1";
    let (state, id) = rt.block_on(async {
        let (state, id, dir) = one_turn(home.path(), "", "initial", &SendOptions::default()).await;
        let runs = acp_of(&state);
        until("initial idle", || runs.acp_handle(&id).is_some_and(|h| !h.busy())).await;

        let transcript_path = acp_store(&state.paths).locate_agent(&id).await.expect("transcript").1;
        let (reached, release) = droppen_acp::testing::intercept_append(&transcript_path, "user");

        let qid = claim_web_message(&state, client_id, &id);
        let sent = send(
            &state,
            &id,
            "acp user write fails during shutdown",
            &SendOptions {
                message_id: Some(qid.clone()),
                ..SendOptions::default()
            },
        )
        .await
        .expect("accepted");
        assert!(!sent.queued);

        tokio::time::timeout(Duration::from_secs(10), reached)
            .await
            .expect("reached user append")
            .expect("intercept open");
        release.send(false).expect("fail user append");

        until("prompt handed off and receipt sent", || {
            prompts(&dir).iter().any(|p| p == "acp user write fails during shutdown")
                && receipt_status(&state, &id, client_id) == Some(ReceiptStatus::Sent)
        })
        .await;
        let left: Vec<String> = state.providers.injections().host.pending().all().into_iter().map(|(q, _)| q).collect();
        assert_eq!(left, vec![qid], "failed user append must retain pending row even after Sent");
        (state, id)
    });

    let (next_rt, after) = crash_and_restart(home.path(), rt, state);
    assert!(after.providers.injections().host.pending().all().is_empty());
    assert_eq!(
        receipt_status(&after, &id, client_id),
        Some(ReceiptStatus::Sent),
        "startup recovery must keep receipt Sent"
    );
    let notices = restart_notices(&after.paths, &id);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("found 1 message that may have already started"), "{}", notices[0]);
    assert!(notices[0].contains("acp user write fails during shutdown"), "{}", notices[0]);
    next_rt.shutdown_timeout(Duration::from_secs(5));
}
