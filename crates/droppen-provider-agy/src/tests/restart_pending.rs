//! Restart recovery for waiting, preparing, and cold-starting Antigravity
//! messages, plus zero-false-positive verification across all normal/error/
//! account-switch/archive endings.

use droppen_provider::receipts::{Claim, Kind};
use droppen_provider::QueueOutcome;
use droppen_sessions::delivery::ReceiptStatus;

use super::*;

fn server_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("server runtime")
}

struct AgyEnv {
    home: tempfile::TempDir,
    work: PathBuf,
    log: PathBuf,
    _agy: crate::testing::AgyBinGuard,
}

impl AgyEnv {
    fn new(limit_marker: Option<&str>) -> Self {
        let home = tempfile::tempdir().expect("tempdir");
        let bin = home.path().join("bin");
        let work = home.path().join("work");
        std::fs::create_dir_all(&bin).expect("bin");
        std::fs::create_dir_all(&work).expect("work");
        let log = home.path().join("agy-log.jsonl");
        let agy_bin = install_fake_agy(&bin, &log, limit_marker);
        let agy = crate::testing::AgyBinGuard::for_home(home.path(), &agy_bin);
        Self { home, work, log, _agy: agy }
    }

    fn log_events(&self, cmd: &str) -> Vec<serde_json::Value> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|v| v["cmd"] == cmd)
            .collect()
    }
}

fn agy(providers: &ProviderRegistry) -> &Agy {
    providers.provider::<Agy>().expect("agy provider")
}

async fn start_in(providers: &ProviderRegistry, dir: &Path, text: &str, options: &SendOptions) -> String {
    agy(providers)
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: &dir.to_string_lossy(),
                text,
                options,
            },
        )
        .await
        .expect("started")
}

async fn send(
    providers: &ProviderRegistry,
    id: &str,
    text: &str,
    options: &SendOptions,
) -> Result<droppen_provider::Sent, droppen_provider::InjectError> {
    agy(providers)
        .run()
        .send(
            providers.gate(),
            SendTo {
                id,
                cwd: None,
                text,
                options,
            },
        )
        .await
}

fn claim_web(providers: &ProviderRegistry, client_id: &str, session_id: &str) -> String {
    let receipts = providers.injections().host.receipts();
    let now = droppen_provider::receipts::now_ms();
    let qid = match receipts
        .claim(client_id, Kind::Message, Source::Agy, Some(session_id), now)
        .expect("claim")
    {
        Claim::Owned { qid } => qid,
        other => panic!("expected owned claim, got {other:?}"),
    };
    receipts.complete(client_id, r#"{"accepted":true,"queued":true}"#, Some(session_id), now);
    qid
}

fn claim_pending(providers: &ProviderRegistry, client_id: &str, session_id: &str) -> String {
    let receipts = providers.injections().host.receipts();
    let now = droppen_provider::receipts::now_ms();
    match receipts
        .claim(client_id, Kind::Message, Source::Agy, Some(session_id), now)
        .expect("claim")
    {
        Claim::Owned { qid } => qid,
        other => panic!("expected owned claim, got {other:?}"),
    }
}

fn receipt_status(providers: &ProviderRegistry, session_id: &str, client_id: &str) -> Option<ReceiptStatus> {
    let receipts = providers.injections().host.receipts();
    let lookup = receipts
        .lookup(Source::Agy, session_id, &[client_id.to_owned()], droppen_provider::receipts::now_ms())
        .expect("lookup");
    lookup.receipts.into_iter().find(|r| r.client_message_id == client_id).map(|r| r.status)
}

fn restart_notices(paths: &Paths, id: &str) -> Vec<String> {
    let file = agy_store(paths).flat_file(id).expect("flat file");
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
fn crash_and_restart(home: &Path, rt: tokio::runtime::Runtime, old: Arc<ProviderRegistry>) -> (tokio::runtime::Runtime, Arc<Paths>, Arc<ProviderRegistry>) {
    rt.shutdown_timeout(Duration::from_secs(5));
    drop(old);
    let next_rt = server_runtime();
    let (paths, fresh) = next_rt.block_on(async {
        let (paths, _accounts, fresh) = setup_agy_providers(home);
        fresh.adopt_all().await;
        (paths, fresh)
    });
    (next_rt, paths, fresh)
}

async fn until(what: &str, mut cond: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(10), async move {
        while !cond() {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

#[test]
fn agy_restart_with_two_waiting_messages_reports_and_fails_receipt_and_no_receipt() {
    let env = AgyEnv::new(None);
    let rt = server_runtime();
    let web_client_id = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbb1";
    let (providers, id) = rt.block_on(async {
        let (_paths, _accounts, providers) = setup_agy_providers(env.home.path());
        let id = start_in(&providers, &env.work, "HOLD_TURN active", &SendOptions::default()).await;
        until("first prompt sent", || env.log_events("prompt").len() == 1).await;

        let web_qid = claim_web(&providers, web_client_id, &id);
        let sent1 = send(
            &providers,
            &id,
            "first agy queued web message",
            &SendOptions {
                message_id: Some(web_qid),
                ..SendOptions::default()
            },
        )
        .await
        .expect("queued 1");
        assert!(sent1.queued);

        let sent2 = send(
            &providers,
            &id,
            "second agy queued cross-session message",
            &SendOptions {
                message_id: Some("agy-peer-qid-2".into()),
                ..SendOptions::default()
            },
        )
        .await
        .expect("queued 2");
        assert!(sent2.queued);
        assert_eq!(providers.injections().host.pending().all().len(), 2);
        (providers, id)
    });

    let (next_rt, paths, after) = crash_and_restart(env.home.path(), rt, providers);
    assert!(after.injections().host.pending().all().is_empty());
    assert_eq!(receipt_status(&after, &id, web_client_id), Some(ReceiptStatus::Failed));
    let notices = restart_notices(&paths, &id);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("before 2 waiting messages were sent"), "{}", notices[0]);
    assert!(notices[0].contains("first agy queued web message"), "{}", notices[0]);
    assert!(notices[0].contains("second agy queued cross-session message"), "{}", notices[0]);
    assert_eq!(env.log_events("prompt").len(), 1, "waiting messages must not auto-rerun");
    next_rt.shutdown_timeout(Duration::from_secs(5));
}

#[test]
fn agy_restart_while_preparing_model_switch_warns_may_have_started() {
    let env = AgyEnv::new(None);
    let rt = server_runtime();
    let web_client_id = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbb2";
    let (providers, id) = rt.block_on(async {
        let (_paths, _accounts, providers) = setup_agy_providers(env.home.path());
        let id = start_in(&providers, &env.work, "first turn", &SendOptions::default()).await;
        wait_turn_done(&providers, &id, 1, &env.log).await;

        std::fs::write(env.work.join("hold_config"), b"1").expect("hold config");
        let web_qid = claim_web(&providers, web_client_id, &id);
        send(
            &providers,
            &id,
            "agy switch model message",
            &SendOptions {
                message_id: Some(web_qid),
                model: Some("claude-sonnet-4-6".into()),
                ..SendOptions::default()
            },
        )
        .await
        .expect("accepted");
        until("set_config_option in flight", || !env.log_events("set_config_option").is_empty()).await;

        let pending = providers.injections().host.pending().all();
        assert_eq!(pending.len(), 1);
        assert!(pending[0].1.taken, "message popped for configure_turn must be marked taken");
        (providers, id)
    });

    let (next_rt, paths, after) = crash_and_restart(env.home.path(), rt, providers);
    assert!(after.injections().host.pending().all().is_empty());
    assert_eq!(receipt_status(&after, &id, web_client_id), Some(ReceiptStatus::Failed));
    let notices = restart_notices(&paths, &id);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("while preparing a message to send"), "{}", notices[0]);
    assert!(notices[0].contains("may have already started"), "{}", notices[0]);
    assert!(notices[0].contains("agy switch model message"), "{}", notices[0]);
    next_rt.shutdown_timeout(Duration::from_secs(5));
}

#[test]
fn agy_restart_during_cold_start_session_load_reports_and_fails() {
    let env = AgyEnv::new(None);
    let rt = server_runtime();
    let web_client_id = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbb3";
    let (providers, id) = rt.block_on(async {
        let (_paths, _accounts, providers) = setup_agy_providers(env.home.path());
        let id = start_in(&providers, &env.work, "first turn", &SendOptions::default()).await;
        wait_turn_done(&providers, &id, 1, &env.log).await;
        agy(&providers).runs.handle_for_test(&id).expect("handle").shutdown().await;
        until("process exited", || agy(&providers).run().resident(&id).is_none()).await;

        std::fs::write(env.work.join("hold_load"), b"1").expect("hold load");
        let web_qid = claim_pending(&providers, web_client_id, &id);
        let (providers_c, id_c) = (providers.clone(), id.clone());
        tokio::spawn(async move {
            let _ = send(
                &providers_c,
                &id_c,
                "agy cold start message during load",
                &SendOptions {
                    message_id: Some(web_qid),
                    ..SendOptions::default()
                },
            )
            .await;
        });
        until("session/load started", || {
            read_open_events(&env.log).iter().any(|e| e["method"] == "session/load")
        })
        .await;
        let pending = providers.injections().host.pending().all();
        assert_eq!(pending.len(), 1);
        assert!(!pending[0].1.taken);
        (providers, id)
    });

    let (next_rt, paths, after) = crash_and_restart(env.home.path(), rt, providers);
    assert!(after.injections().host.pending().all().is_empty());
    assert_eq!(receipt_status(&after, &id, web_client_id), Some(ReceiptStatus::Failed));
    let notices = restart_notices(&paths, &id);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("before 1 waiting message was sent"), "{}", notices[0]);
    assert!(notices[0].contains("agy cold start message during load"), "{}", notices[0]);
    next_rt.shutdown_timeout(Duration::from_secs(5));
}

#[test]
fn agy_restart_never_touches_archived_or_deleted_files_and_keeps_sent_receipts() {
    let env = AgyEnv::new(None);
    let rt = server_runtime();
    let c_arch = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbb4";
    let c_miss = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbb5";
    let c_sent = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbb6";
    let missing_id = "missing-agy-session";

    let (providers, archived_id, sent_id, archived_path, active_path, archived_bytes_before) = rt.block_on(async {
        let (paths, _accounts, providers) = setup_agy_providers(env.home.path());
        let archived_id = start_in(&providers, &env.work, "archive me", &SendOptions::default()).await;
        wait_turn_done(&providers, &archived_id, 1, &env.log).await;
        agy(&providers).run().archive(providers.gate(), &archived_id).await.expect("archived");

        let archived_path = agy_store(&paths).locate_flat_archived(&archived_id).await.expect("archived path");
        let active_path = agy_store(&paths).flat_file(&archived_id).expect("active path");
        let archived_bytes_before = std::fs::read(&archived_path).expect("read archived");

        let q_arch = claim_web(&providers, c_arch, &archived_id);
        providers.injections().host.pending().record(&q_arch, Source::Agy, &archived_id, "stale archived agy");

        let q_miss = claim_web(&providers, c_miss, missing_id);
        providers.injections().host.pending().record(&q_miss, Source::Agy, missing_id, "stale deleted agy");

        let sent_id = start_in(&providers, &env.work, "sent session", &SendOptions::default()).await;
        wait_turn_done(&providers, &sent_id, 2, &env.log).await;
        let q_sent = claim_web(&providers, c_sent, &sent_id);
        providers
            .injections()
            .host
            .receipts()
            .mark(&q_sent, ReceiptStatus::Sent, &sent_id, droppen_provider::receipts::now_ms());
        providers.injections().host.pending().record(&q_sent, Source::Agy, &sent_id, "already sent agy");
        (providers, archived_id, sent_id, archived_path, active_path, archived_bytes_before)
    });

    let (next_rt, paths, after) = crash_and_restart(env.home.path(), rt, providers);
    assert!(after.injections().host.pending().all().is_empty());
    assert_eq!(
        std::fs::read(&archived_path).expect("read archived after"),
        archived_bytes_before,
        "archived transcript must be byte-for-byte unchanged"
    );
    assert!(!active_path.exists(), "must never recreate active transcript beside archived one");
    assert!(next_rt.block_on(agy_store(&paths).locate_flat(missing_id)).is_none());
    assert_eq!(receipt_status(&after, &archived_id, c_arch), Some(ReceiptStatus::Failed));
    assert_eq!(receipt_status(&after, missing_id, c_miss), Some(ReceiptStatus::Failed));
    assert_eq!(receipt_status(&after, &sent_id, c_sent), Some(ReceiptStatus::Sent), "sent receipt must stay sent");
    assert!(restart_notices(&paths, &sent_id).is_empty());
    next_rt.shutdown_timeout(Duration::from_secs(5));
}

#[test]
fn agy_no_false_notices_after_all_clean_and_error_endings_with_positive_control() {
    let env = AgyEnv::new(None);
    let rt = server_runtime();
    let (providers, clean_ids, del_file, id_ctrl) = rt.block_on(async {
        let (paths, accounts, providers) = setup_agy_providers(env.home.path());
        let mk = |name: &str| {
            let dir = env.home.path().join(name);
            std::fs::create_dir_all(&dir).expect("dir");
            dir
        };
        let d_normal = mk("d-normal");
        let d_withdraw = mk("d-withdraw");
        let d_stop = mk("d-stop");
        let d_exit = mk("d-exit");
        let d_switch_fail = mk("d-switch-fail");
        let d_farch = mk("d-farch");
        let d_del = mk("d-del");
        let d_ctrl = mk("d-ctrl");

        // 1. Normal completion.
        let id_normal = start_in(&providers, &d_normal, "normal", &SendOptions::default()).await;
        until("normal idle", || agy(&providers).run().resident(&id_normal).is_some_and(|s| s.phase == droppen_provider::Phase::Idle)).await;

        // 2. Withdraw queued message.
        let id_withdraw = start_in(&providers, &d_withdraw, "HOLD_TURN busy", &SendOptions::default()).await;
        until("withdraw active", || agy(&providers).run().resident(&id_withdraw).is_some_and(|s| s.phase == droppen_provider::Phase::Working)).await;
        send(&providers, &id_withdraw, "drop me", &SendOptions { message_id: Some("aq-wd".into()), ..SendOptions::default() }).await.expect("q");
        assert_eq!(agy(&providers).run().drop_queued(&id_withdraw, "aq-wd").await, QueueOutcome::Done);
        std::fs::write(d_withdraw.join("release_turn"), b"1").expect("release");
        until("withdraw idle", || agy(&providers).run().resident(&id_withdraw).is_some_and(|s| s.phase == droppen_provider::Phase::Idle)).await;

        // 3. Double-stop force kill with queued message.
        let id_stop = start_in(&providers, &d_stop, "HOLD_TURN stop", &SendOptions::default()).await;
        until("stop active", || agy(&providers).run().resident(&id_stop).is_some_and(|s| s.phase == droppen_provider::Phase::Working)).await;
        send(&providers, &id_stop, "queued before double stop", &SendOptions { message_id: Some("aq-stop".into()), ..SendOptions::default() }).await.expect("q");
        assert!(agy(&providers).run().interrupt(&id_stop));
        assert!(agy(&providers).run().interrupt(&id_stop));
        until("stop exited", || agy(&providers).run().resident(&id_stop).is_none()).await;

        // 4. Agent exits mid-turn with queued message.
        let id_exit = start_in(&providers, &d_exit, "HOLD_TURN exit", &SendOptions::default()).await;
        until("exit active", || agy(&providers).run().resident(&id_exit).is_some_and(|s| s.phase == droppen_provider::Phase::Working)).await;
        send(&providers, &id_exit, "queued before exit", &SendOptions { message_id: Some("aq-exit".into()), ..SendOptions::default() }).await.expect("q");
        std::fs::write(d_exit.join("exit_turn"), b"1").expect("exit");
        until("exit gone", || agy(&providers).run().resident(&id_exit).is_none()).await;

        // 5. Account switch respawn failure in pump with queued message behind it.
        let bad_acc = accounts.create("Bad Switch", AccountProvider::Agy, Credential::NativeLogin).await.expect("acc");
        let id_switch = start_in(&providers, &d_switch_fail, "HOLD_TURN sw", &SendOptions::default()).await;
        until("switch active", || agy(&providers).run().resident(&id_switch).is_some_and(|s| s.phase == droppen_provider::Phase::Working)).await;
        std::fs::write(d_switch_fail.join("fail_spawn"), b"1").expect("fail spawn");
        send(
            &providers,
            &id_switch,
            "switch account fails",
            &SendOptions {
                account: AccountChoice::Account(bad_acc.id),
                message_id: Some("aq-sw1".into()),
                ..SendOptions::default()
            },
        )
        .await
        .expect("q1");
        send(&providers, &id_switch, "behind failed switch", &SendOptions { message_id: Some("aq-sw2".into()), ..SendOptions::default() }).await.expect("q2");
        std::fs::write(d_switch_fail.join("release_turn"), b"1").expect("release");
        until("switch driver exited", || agy(&providers).run().resident(&id_switch).is_none()).await;

        // 6. Force archive (interrupt + drop queued + archive).
        let id_farch = start_in(&providers, &d_farch, "HOLD_TURN farch", &SendOptions::default()).await;
        until("farch active", || agy(&providers).run().resident(&id_farch).is_some_and(|s| s.phase == droppen_provider::Phase::Working)).await;
        send(&providers, &id_farch, "queued before farch", &SendOptions { message_id: Some("aq-fa".into()), ..SendOptions::default() }).await.expect("q");
        assert!(agy(&providers).run().interrupt(&id_farch));
        assert_eq!(agy(&providers).run().drop_queued(&id_farch, "aq-fa").await, QueueOutcome::Done);
        std::fs::write(d_farch.join("release_turn"), b"1").expect("release");
        until("farch idle", || agy(&providers).run().resident(&id_farch).is_some_and(|s| s.phase == droppen_provider::Phase::Idle)).await;
        agy(&providers).run().archive(providers.gate(), &id_farch).await.expect("archived");

        // 7. Deleted transcript after clean turn.
        let id_del = start_in(&providers, &d_del, "delete me", &SendOptions::default()).await;
        until("del idle", || agy(&providers).run().resident(&id_del).is_some_and(|s| s.phase == droppen_provider::Phase::Idle)).await;
        let del_file = agy_store(&paths).locate_flat(&id_del).await.expect("del file");
        std::fs::remove_file(&del_file).expect("delete transcript");

        assert!(providers.injections().host.pending().all().is_empty(), "all settled paths must leave 0 pending rows");

        // Positive control: one session with a waiting message that MUST produce a restart notice.
        let id_ctrl = start_in(&providers, &d_ctrl, "HOLD_TURN ctrl", &SendOptions::default()).await;
        until("ctrl active", || agy(&providers).run().resident(&id_ctrl).is_some_and(|s| s.phase == droppen_provider::Phase::Working)).await;
        send(&providers, &id_ctrl, "agy control waiting message", &SendOptions::default()).await.expect("ctrl q");

        (providers, vec![id_normal, id_withdraw, id_stop, id_exit, id_switch], del_file, id_ctrl)
    });

    let (next_rt, paths, after) = crash_and_restart(env.home.path(), rt, providers);
    assert!(after.injections().host.pending().all().is_empty());
    for clean_id in &clean_ids {
        assert!(restart_notices(&paths, clean_id).is_empty(), "unexpected restart notice for {clean_id}");
    }
    assert!(!del_file.exists(), "deleted transcript must stay deleted");
    let ctrl_notices = restart_notices(&paths, &id_ctrl);
    assert_eq!(ctrl_notices.len(), 1, "positive control must produce restart notice: {ctrl_notices:?}");
    assert!(ctrl_notices[0].contains("agy control waiting message"), "{}", ctrl_notices[0]);
    next_rt.shutdown_timeout(Duration::from_secs(5));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agy_rotation_continuation_is_never_persisted_as_pending() {
    let home = tempfile::tempdir().expect("tempdir");
    let bin = home.path().join("bin");
    let work = home.path().join("work");
    std::fs::create_dir_all(&bin).expect("bin");
    std::fs::create_dir_all(&work).expect("work");
    let log = home.path().join("agy-log.jsonl");
    let (_paths, accounts, providers) = setup_agy_providers(home.path());
    let acct_a = accounts.create("Acct A", AccountProvider::Agy, Credential::NativeLogin).await.expect("a");
    let _acct_b = accounts.create("Acct B", AccountProvider::Agy, Credential::NativeLogin).await.expect("b");
    let agy_bin = install_fake_agy(&bin, &log, Some(&acct_a.id));
    let _agy = crate::testing::AgyBinGuard::for_home(home.path(), &agy_bin);

    let id = start_in(
        &providers,
        &work,
        "trigger limit on A",
        &SendOptions {
            account: AccountChoice::Account(acct_a.id),
            ..SendOptions::default()
        },
    )
    .await;
    until("rotation switched to B", || read_open_events(&log).len() >= 2).await;
    wait_turn_done(&providers, &id, 2, &log).await;
    assert!(
        providers.injections().host.pending().all().is_empty(),
        "internal rotation continuations must never leave pending rows"
    );
}

#[test]
fn agy_cold_start_caller_abort_clears_pending_and_fails_receipt() {
    let env = AgyEnv::new(None);
    let rt = server_runtime();
    let web_client_id = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbb10";
    let (providers, id) = rt.block_on(async {
        let (_paths, _accounts, providers) = setup_agy_providers(env.home.path());
        let id = start_in(&providers, &env.work, "first turn", &SendOptions::default()).await;
        wait_turn_done(&providers, &id, 1, &env.log).await;
        agy(&providers).runs.handle_for_test(&id).expect("handle").shutdown().await;
        until("process exited", || agy(&providers).run().resident(&id).is_none()).await;

        std::fs::write(env.work.join("hold_load"), b"1").expect("hold load");
        let web_qid = claim_pending(&providers, web_client_id, &id);
        let (providers_c, id_c) = (providers.clone(), id.clone());
        let send_task = tokio::spawn(async move {
            let _ = send(
                &providers_c,
                &id_c,
                "agy aborted cold start message",
                &SendOptions {
                    message_id: Some(web_qid),
                    ..SendOptions::default()
                },
            )
            .await;
        });
        until("session/load started", || {
            read_open_events(&env.log).iter().any(|e| e["method"] == "session/load")
        })
        .await;
        assert_eq!(providers.injections().host.pending().all().len(), 1);

        send_task.abort();
        assert!(send_task.await.expect_err("aborted").is_cancelled());
        assert!(agy(&providers).run().resident(&id).is_none(), "placeholder removed on abort");
        until("pending cleared after abort", || providers.injections().host.pending().all().is_empty()).await;
        (providers, id)
    });

    let (next_rt, paths, after) = crash_and_restart(env.home.path(), rt, providers);
    assert!(after.injections().host.pending().all().is_empty());
    assert_eq!(receipt_status(&after, &id, web_client_id), Some(ReceiptStatus::Failed));
    assert!(
        restart_notices(&paths, &id).is_empty(),
        "aborted cold start must not produce a false restart notice"
    );
    next_rt.shutdown_timeout(Duration::from_secs(5));
}

#[test]
fn agy_cold_start_second_message_sender_abort_settles_cleanly() {
    let env = AgyEnv::new(None);
    let rt = server_runtime();
    let c1_ok = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbb11";
    let c2_ok = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbb12";
    let c1_abort = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbb13";
    let c2_abort = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbb14";
    let (providers, id_ok, id_abort) = rt.block_on(async {
        let (_paths, _accounts, providers) = setup_agy_providers(env.home.path());

        // Case A: load succeeds after the second sender aborts; the second
        // message is already in the placeholder channel, runs after the first,
        // settles Sent, and leaves 0 pending rows.
        let id_ok = start_in(&providers, &env.work, "ok first turn", &SendOptions::default()).await;
        wait_turn_done(&providers, &id_ok, 1, &env.log).await;
        agy(&providers).runs.handle_for_test(&id_ok).expect("handle").shutdown().await;
        until("ok exited", || agy(&providers).run().resident(&id_ok).is_none()).await;

        std::fs::write(env.work.join("hold_load"), b"1").expect("hold load");
        let q1 = claim_pending(&providers, c1_ok, &id_ok);
        let q2 = claim_pending(&providers, c2_ok, &id_ok);
        let (p1, i1) = (providers.clone(), id_ok.clone());
        let first = tokio::spawn(async move {
            send(
                &p1,
                &i1,
                "cold first ok",
                &SendOptions {
                    message_id: Some(q1),
                    ..SendOptions::default()
                },
            )
            .await
        });
        until("first session/load", || {
            read_open_events(&env.log).iter().filter(|e| e["method"] == "session/load").count() == 1
        })
        .await;
        let handed_before = providers.injections().host.steps().len();
        let (p2, i2) = (providers.clone(), id_ok.clone());
        let second = tokio::spawn(async move {
            send(
                &p2,
                &i2,
                "cold second aborted ok",
                &SendOptions {
                    message_id: Some(q2),
                    ..SendOptions::default()
                },
            )
            .await
        });
        until("second handed over", || {
            providers.injections().host.steps()[handed_before..]
                .iter()
                .any(|s| s.what == "agent message handed over")
        })
        .await;
        assert_eq!(providers.injections().host.pending().all().len(), 1, "second is not recorded until driver takes it");
        second.abort();
        assert!(second.await.expect_err("second aborted").is_cancelled());

        std::fs::remove_file(env.work.join("hold_load")).expect("release load");
        first.await.expect("join").expect("first taken");
        wait_turn_done(&providers, &id_ok, 3, &env.log).await;
        assert!(providers.injections().host.pending().all().is_empty());

        // Case B: both senders abort during session/load; placeholder drops the
        // second message before the driver sees it, leaving 0 pending rows and
        // marking only the first message failed (second remains unknown/unaccepted).
        let id_abort = start_in(&providers, &env.work, "abort first turn", &SendOptions::default()).await;
        wait_turn_done(&providers, &id_abort, 4, &env.log).await;
        agy(&providers).runs.handle_for_test(&id_abort).expect("handle").shutdown().await;
        until("abort exited", || agy(&providers).run().resident(&id_abort).is_none()).await;

        std::fs::write(env.work.join("hold_load"), b"1").expect("hold load");
        let qa1 = claim_pending(&providers, c1_abort, &id_abort);
        let qa2 = claim_pending(&providers, c2_abort, &id_abort);
        let (pa1, ia1) = (providers.clone(), id_abort.clone());
        let first_a = tokio::spawn(async move {
            let _ = send(
                &pa1,
                &ia1,
                "cold first aborted",
                &SendOptions {
                    message_id: Some(qa1),
                    ..SendOptions::default()
                },
            )
            .await;
        });
        until("second session/load", || {
            read_open_events(&env.log).iter().filter(|e| e["method"] == "session/load").count() == 2
        })
        .await;
        let handed_before_b = providers.injections().host.steps().len();
        let (pa2, ia2) = (providers.clone(), id_abort.clone());
        let second_a = tokio::spawn(async move {
            let _ = send(
                &pa2,
                &ia2,
                "cold second dropped",
                &SendOptions {
                    message_id: Some(qa2),
                    ..SendOptions::default()
                },
            )
            .await;
        });
        until("second_a handed over", || {
            providers.injections().host.steps()[handed_before_b..]
                .iter()
                .any(|s| s.what == "agent message handed over")
        })
        .await;
        second_a.abort();
        assert!(second_a.await.expect_err("second_a aborted").is_cancelled());
        first_a.abort();
        assert!(first_a.await.expect_err("first_a aborted").is_cancelled());
        until("pending cleared after abort_b", || providers.injections().host.pending().all().is_empty()).await;
        (providers, id_ok, id_abort)
    });

    let (next_rt, paths, after) = crash_and_restart(env.home.path(), rt, providers);
    assert!(after.injections().host.pending().all().is_empty());
    assert_eq!(receipt_status(&after, &id_ok, c1_ok), Some(ReceiptStatus::Sent));
    assert_eq!(receipt_status(&after, &id_ok, c2_ok), Some(ReceiptStatus::Sent));
    assert_eq!(receipt_status(&after, &id_abort, c1_abort), Some(ReceiptStatus::Failed));
    assert_eq!(receipt_status(&after, &id_abort, c2_abort), None, "unaccepted second claim stays unknown");
    assert!(restart_notices(&paths, &id_ok).is_empty());
    assert!(restart_notices(&paths, &id_abort).is_empty());
    next_rt.shutdown_timeout(Duration::from_secs(5));
}
