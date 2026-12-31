//! Restart recovery for waiting, preparing, and cold-starting Antigravity
//! messages, plus zero-false-positive verification across all normal/error/
//! account-switch/archive endings.

use droppen_provider::receipts::{Claim, Kind, StoredReceipt};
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
    providers.send_to_session(Source::Agy, id, None, text, options).await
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
        .filter(|m| m.contains("After a restart, Droppen found"))
        .collect()
}

fn crash_and_restart(
    home: &Path,
    rt: tokio::runtime::Runtime,
    old: Arc<ProviderRegistry>,
) -> (tokio::runtime::Runtime, Arc<Paths>, Arc<ProviderRegistry>) {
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

/// Wait until direct child `pid` has exited (its file descriptors are closed)
/// without reaping it so [`droppen_acp::runtime::Process::kill`] still reaps it.
async fn wait_child_exited(pid: libc::pid_t) {
    until("killed child to exit", || {
        // SAFETY: `info` is a zeroed out-parameter and `waitid` with
        // `WNOHANG | WNOWAIT` only inspects direct child `pid` without reaping.
        unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            let rc = libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT);
            if rc == 0 {
                info.si_pid() != 0 && matches!(info.si_code, libc::CLD_EXITED | libc::CLD_KILLED | libc::CLD_DUMPED)
            } else {
                // Already reaped by the driver or PID 1.
                std::io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD)
            }
        }
    })
    .await;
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
    assert!(notices[0].contains("found 2 messages that were never sent"), "{}", notices[0]);
    assert!(notices[0].contains("first agy queued web message"), "{}", notices[0]);
    assert!(notices[0].contains("second agy queued cross-session message"), "{}", notices[0]);
    assert_eq!(env.log_events("prompt").len(), 1, "waiting messages must not auto-rerun");
    next_rt.shutdown_timeout(Duration::from_secs(5));
}

#[test]
fn agy_graceful_shutdown_channel_close_preserves_pending_for_startup_recovery() {
    // Exercise the real `cmds.recv() => None` (`host_dropped`) path by dropping
    // `ProviderRegistry` while `rt` is still alive so the driver observes the
    // closed command channel before shutdown completes.
    let env = AgyEnv::new(None);
    let rt = server_runtime();
    let web_client_id = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbb20";
    let (id, qid) = rt.block_on(async {
        let (_paths, _accounts, providers) = setup_agy_providers(env.home.path());
        let id = start_in(&providers, &env.work, "HOLD_TURN active", &SendOptions::default()).await;
        until("first prompt sent", || env.log_events("prompt").len() == 1).await;

        let qid = claim_web(&providers, web_client_id, &id);
        send(
            &providers,
            &id,
            "queued across graceful channel close",
            &SendOptions {
                message_id: Some(qid.clone()),
                ..SendOptions::default()
            },
        )
        .await
        .expect("queued");
        assert_eq!(providers.injections().host.pending().all().len(), 1);
        let host = providers.injections().host.clone();
        let driver_state = agy(&providers).runs.handle_for_test(&id).expect("handle").state_weak();
        drop(providers);
        until("driver exited after channel close", || driver_state.strong_count() == 0).await;
        assert_eq!(host.pending().all().len(), 1, "channel-close shutdown must not delete pending rows");
        assert_eq!(host.receipts().stored_status(&qid), Some(StoredReceipt::Queued));
        (id, qid)
    });
    rt.shutdown_timeout(Duration::from_secs(5));

    let next_rt = server_runtime();
    let (paths, after) = next_rt.block_on(async {
        let (paths, _accounts, fresh) = setup_agy_providers(env.home.path());
        fresh.adopt_all().await;
        (paths, fresh)
    });
    assert!(after.injections().host.pending().all().is_empty());
    assert_eq!(after.injections().host.receipts().stored_status(&qid), Some(StoredReceipt::Failed));
    let notices = restart_notices(&paths, &id);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("queued across graceful channel close"), "{}", notices[0]);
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
    assert!(notices[0].contains("found 1 message that may have already started"), "{}", notices[0]);
    assert!(notices[0].contains("may have already started"), "{}", notices[0]);
    assert!(notices[0].contains("agy switch model message"), "{}", notices[0]);
    next_rt.shutdown_timeout(Duration::from_secs(5));
}

#[test]
fn agy_new_session_first_message_is_recorded_until_sent() {
    let env = AgyEnv::new(None);
    let rt = server_runtime();
    let (providers, id) = rt.block_on(async {
        let (_paths, _accounts, providers) = setup_agy_providers(env.home.path());
        std::fs::write(env.work.join("hold_config"), b"1").expect("hold config");
        let id = providers
            .start_new_session(
                Source::Agy,
                &env.work.to_string_lossy(),
                "brand new agy first message",
                &SendOptions {
                    model: Some("claude-sonnet-4-6".into()),
                    ..SendOptions::default()
                },
            )
            .await
            .expect("started");
        until("set_config_option in flight", || !env.log_events("set_config_option").is_empty()).await;
        let pending = providers.injections().host.pending().all();
        assert_eq!(pending.len(), 1, "new session first message must be recorded by driver");
        assert!(pending[0].1.taken);
        (providers, id)
    });

    let (next_rt, paths, after) = crash_and_restart(env.home.path(), rt, providers);
    assert!(after.injections().host.pending().all().is_empty());
    let notices = restart_notices(&paths, &id);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("brand new agy first message"), "{}", notices[0]);
    next_rt.shutdown_timeout(Duration::from_secs(5));
}

#[test]
fn agy_restart_during_cold_start_with_four_waiting_reports_all_and_allows_same_id_retry() {
    let env = AgyEnv::new(None);
    let rt = server_runtime();
    let c1 = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbb3";
    let c2 = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbb21";
    let c3 = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbb22";
    let (providers, id, q1) = rt.block_on(async {
        let (_paths, _accounts, providers) = setup_agy_providers(env.home.path());
        let id = start_in(&providers, &env.work, "first turn", &SendOptions::default()).await;
        wait_turn_done(&providers, &id, 1, &env.log).await;
        agy(&providers).runs.handle_for_test(&id).expect("handle").shutdown().await;
        until("process exited", || agy(&providers).run().resident(&id).is_none()).await;

        std::fs::write(env.work.join("hold_load"), b"1").expect("hold load");
        let q1 = claim_pending(&providers, c1, &id);
        let q2 = claim_pending(&providers, c2, &id);
        let q3 = claim_pending(&providers, c3, &id);
        let msgs = [
            (Some(q1.clone()), "agy cold web one"),
            (Some(q2), "agy cold web two"),
            (Some(q3), "agy cold web three"),
            (None, "agy cold peer four"),
        ];
        for (idx, (qid, text)) in msgs.into_iter().enumerate() {
            let (providers_c, id_c) = (providers.clone(), id.clone());
            tokio::spawn(async move {
                let _ = send(
                    &providers_c,
                    &id_c,
                    text,
                    &SendOptions {
                        message_id: qid,
                        ..SendOptions::default()
                    },
                )
                .await;
            });
            if idx == 0 {
                until("session/load started", || {
                    read_open_events(&env.log).iter().any(|e| e["method"] == "session/load")
                })
                .await;
            }
        }
        until("all 4 pending recorded", || providers.injections().host.pending().all().len() == 4).await;
        (providers, id, q1)
    });

    // Crash while `hold_load` is still in place so the old agent cannot finish
    // `session/load` and pop the first waiting message before shutdown.
    let (next_rt, paths, after) = crash_and_restart(env.home.path(), rt, providers);
    std::fs::remove_file(env.work.join("hold_load")).expect("release load");
    assert!(after.injections().host.pending().all().is_empty());
    let notices = restart_notices(&paths, &id);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("found 4 messages that were never sent"), "{}", notices[0]);
    for text in ["agy cold web one", "agy cold web two", "agy cold web three", "agy cold peer four"] {
        assert!(notices[0].contains(text), "missing {text:?} in {}", notices[0]);
    }
    let receipts = after.injections().host.receipts();
    let lookup = receipts
        .lookup(Source::Agy, &id, &[c1.into(), c2.into(), c3.into()], droppen_provider::receipts::now_ms())
        .expect("lookup");
    assert!(
        lookup.receipts.is_empty(),
        "pending claims must not flip to failed: {:?}",
        lookup.receipts
    );
    assert_eq!(lookup.unknown.len(), 3, "pending claims stay unknown: {:?}", lookup.unknown);

    next_rt.block_on(async {
        let now = droppen_provider::receipts::now_ms();
        let flight = match receipts.claim(c1, Kind::Message, Source::Agy, Some(&id), now).expect("claim") {
            Claim::InFlight(f) => f,
            other => panic!("expected stale in-flight claim, got {other:?}"),
        };
        assert!(flight.stale && flight.status == "pending");
        assert!(receipts.take_over(c1, flight.created_ms, now).expect("take_over"));
        send(
            &after,
            &id,
            "agy cold web one",
            &SendOptions {
                message_id: Some(q1.clone()),
                ..SendOptions::default()
            },
        )
        .await
        .expect("retry succeeded");
        wait_turn_done(&after, &id, 2, &env.log).await;
        assert_eq!(receipts.stored_status(&q1), Some(StoredReceipt::Sent));
        assert!(after.injections().host.pending().all().is_empty());
    });
    next_rt.shutdown_timeout(Duration::from_secs(5));
}

#[test]
fn agy_load_exit_once_retries_on_fresh_process_with_sent_receipt() {
    let env = AgyEnv::new(None);
    let rt = server_runtime();
    let (providers, id, qid) = rt.block_on(async {
        let (_paths, _accounts, providers) = setup_agy_providers(env.home.path());
        let id = start_in(&providers, &env.work, "first turn", &SendOptions::default()).await;
        wait_turn_done(&providers, &id, 1, &env.log).await;

        agy(&providers).runs.handle_for_test(&id).expect("handle").shutdown().await;
        until("process exited", || agy(&providers).run().resident(&id).is_none()).await;

        let loads_before = read_open_events(&env.log).iter().filter(|e| e["method"] == "session/load").count();
        let prompts_before = env.log_events("prompt").len();
        let hold = agy(&providers).runs.hold_driver_starts();
        let client_id = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbc00";
        let qid = claim_pending(&providers, client_id, &id);
        let opts = SendOptions {
            message_id: Some(qid.clone()),
            ..SendOptions::default()
        };
        let (p_c, i_c) = (providers.clone(), id.clone());
        let task = tokio::spawn(async move { send(&p_c, &i_c, "survives load exit once", &opts).await });
        until("driver started", || hold.waiting() >= 1).await;

        // Kill the loaded agent while the driver is held at start, then let
        // that first driver proceed only once `Event::Closed` is in `conn.events`
        // and ahead of `Cmd::Send` so `send_to_session` takes the fresh-process
        // retry path deterministically.
        let pid = read_open_events(&env.log).last().and_then(|e| e["pid"].as_i64()).expect("agy pid") as libc::pid_t;
        // SAFETY: `pid` is the fake `agy acp` child spawned by this test.
        unsafe {
            libc::kill(pid, libc::SIGKILL);
        }
        hold.release_after_closed();
        hold.release();

        let sent = tokio::time::timeout(Duration::from_secs(20), task)
            .await
            .expect("retry send finished in time")
            .expect("join")
            .expect("retry send succeeded");
        assert!(!sent.queued, "retried opening message must run immediately: {sent:?}");

        let loads_after = read_open_events(&env.log).iter().filter(|e| e["method"] == "session/load").count();
        assert_eq!(loads_after, loads_before + 2, "must reopen on a fresh process after load exit");
        wait_turn_done(&providers, &id, prompts_before + 1, &env.log).await;
        assert_eq!(
            env.log_events("prompt").len(),
            prompts_before + 1,
            "retried message must be prompted exactly once"
        );
        assert_eq!(
            providers.injections().host.receipts().stored_status(&qid),
            Some(StoredReceipt::Sent),
            "retry on fresh process must settle Sent, never Failed"
        );
        assert!(providers.injections().host.pending().all().is_empty());
        (providers, id, qid)
    });

    let (next_rt, paths, after) = crash_and_restart(env.home.path(), rt, providers);
    assert_eq!(after.injections().host.receipts().stored_status(&qid), Some(StoredReceipt::Sent));
    assert!(after.injections().host.pending().all().is_empty());
    assert!(restart_notices(&paths, &id).is_empty());
    next_rt.shutdown_timeout(Duration::from_secs(5));
}

#[test]
fn agy_cold_start_caller_disconnect_still_finishes_and_clears_pending() {
    let env = AgyEnv::new(None);
    let rt = server_runtime();
    let client_id = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbb24";
    let (providers, id, qid) = rt.block_on(async {
        let (_paths, _accounts, providers) = setup_agy_providers(env.home.path());
        let id = start_in(&providers, &env.work, "first turn", &SendOptions::default()).await;
        wait_turn_done(&providers, &id, 1, &env.log).await;
        agy(&providers).runs.handle_for_test(&id).expect("handle").shutdown().await;
        until("process exited", || agy(&providers).run().resident(&id).is_none()).await;

        std::fs::write(env.work.join("hold_load"), b"1").expect("hold load");
        let qid = claim_pending(&providers, client_id, &id);
        let (providers_c, id_c, qid_c) = (providers.clone(), id.clone(), qid.clone());
        let caller = tokio::spawn(async move {
            let _ = send(
                &providers_c,
                &id_c,
                "agy caller disconnected mid load",
                &SendOptions {
                    message_id: Some(qid_c),
                    ..SendOptions::default()
                },
            )
            .await;
        });
        until("session/load started", || {
            read_open_events(&env.log).iter().any(|e| e["method"] == "session/load")
        })
        .await;
        caller.abort();
        assert!(caller.await.expect_err("aborted").is_cancelled());

        std::fs::remove_file(env.work.join("hold_load")).expect("release load");
        wait_turn_done(&providers, &id, 2, &env.log).await;
        assert_eq!(providers.injections().host.receipts().stored_status(&qid), Some(StoredReceipt::Sent));
        assert!(providers.injections().host.pending().all().is_empty());
        (providers, id, qid)
    });

    let (next_rt, paths, after) = crash_and_restart(env.home.path(), rt, providers);
    assert_eq!(after.injections().host.receipts().stored_status(&qid), Some(StoredReceipt::Sent));
    assert!(restart_notices(&paths, &id).is_empty());
    next_rt.shutdown_timeout(Duration::from_secs(5));
}

#[test]
fn agy_reopen_failure_and_refused_send_leave_zero_pending_and_no_false_notice() {
    let env = AgyEnv::new(None);
    let rt = server_runtime();
    let (providers, id_err, id_arch) = rt.block_on(async {
        let (_paths, _accounts, providers) = setup_agy_providers(env.home.path());
        let id_err = start_in(&providers, &env.work, "init err", &SendOptions::default()).await;
        wait_turn_done(&providers, &id_err, 1, &env.log).await;
        agy(&providers).runs.handle_for_test(&id_err).expect("handle").shutdown().await;
        until("err exited", || agy(&providers).run().resident(&id_err).is_none()).await;

        let id_arch = start_in(&providers, &env.work, "init arch", &SendOptions::default()).await;
        wait_turn_done(&providers, &id_arch, 2, &env.log).await;
        agy(&providers).run().archive(providers.gate(), &id_arch).await.expect("archived");

        std::fs::write(env.work.join("fail_load_internal"), b"1").expect("fail load");
        assert!(send(&providers, &id_err, "reopen fails", &SendOptions::default()).await.is_err());
        assert!(send(&providers, &id_arch, "refused archived", &SendOptions::default()).await.is_err());
        assert!(send(&providers, "missing-agy-session", "refused missing", &SendOptions::default())
            .await
            .is_err());
        assert!(providers.injections().host.pending().all().is_empty());
        (providers, id_err, id_arch)
    });

    let (next_rt, paths, after) = crash_and_restart(env.home.path(), rt, providers);
    assert!(after.injections().host.pending().all().is_empty());
    assert!(restart_notices(&paths, &id_err).is_empty());
    assert!(restart_notices(&paths, &id_arch).is_empty());
    next_rt.shutdown_timeout(Duration::from_secs(5));
}

#[test]
fn agy_restart_readonly_retains_row_and_truncated_line_prepends_newline() {
    let env = AgyEnv::new(None);
    let rt = server_runtime();
    let c_trunc = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbb25";
    let c_ro = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbb26";
    let (providers, id_trunc, id_ro, ro_file, ro_blocks_write) = rt.block_on(async {
        let (paths, _accounts, providers) = setup_agy_providers(env.home.path());
        let id_trunc = start_in(&providers, &env.work, "trunc init", &SendOptions::default()).await;
        wait_turn_done(&providers, &id_trunc, 1, &env.log).await;
        let trunc_file = agy_store(&paths).flat_file(&id_trunc).expect("trunc file");
        let mut raw = std::fs::read(&trunc_file).expect("read");
        raw.extend_from_slice(br#"{"type":"assistant","text":"cut off without newline"#);
        std::fs::write(&trunc_file, raw).expect("write truncated");
        let q_trunc = claim_web(&providers, c_trunc, &id_trunc);
        providers
            .injections()
            .host
            .note_waiting(Source::Agy, &id_trunc, &q_trunc, "agy after truncated line");

        let id_ro = start_in(&providers, &env.work, "ro init", &SendOptions::default()).await;
        wait_turn_done(&providers, &id_ro, 2, &env.log).await;
        let ro_file = agy_store(&paths).flat_file(&id_ro).expect("ro file");
        let mut perms = std::fs::metadata(&ro_file).expect("meta").permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&ro_file, perms).expect("chmod ro");
        let ro_blocks_write = std::fs::OpenOptions::new().append(true).open(&ro_file).is_err();
        if ro_blocks_write {
            let q_ro = claim_web(&providers, c_ro, &id_ro);
            providers.injections().host.note_waiting(Source::Agy, &id_ro, &q_ro, "agy while readonly");
        }
        (providers, id_trunc, id_ro, ro_file, ro_blocks_write)
    });

    let (next_rt, paths, after) = crash_and_restart(env.home.path(), rt, providers);
    let trunc_notices = restart_notices(&paths, &id_trunc);
    assert_eq!(trunc_notices.len(), 1, "leading newline must keep notice valid JSON: {trunc_notices:?}");
    assert!(trunc_notices[0].contains("agy after truncated line"), "{}", trunc_notices[0]);
    assert_eq!(receipt_status(&after, &id_trunc, c_trunc), Some(ReceiptStatus::Failed));

    if ro_blocks_write {
        assert_eq!(after.injections().host.pending().all().len(), 1, "read-only failure keeps row");
        assert_eq!(receipt_status(&after, &id_ro, c_ro), Some(ReceiptStatus::Queued));
        assert!(restart_notices(&paths, &id_ro).is_empty());

        let mut perms = std::fs::metadata(&ro_file).expect("meta").permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        std::fs::set_permissions(&ro_file, perms).expect("chmod rw");
        let (third_rt, third_paths, third) = crash_and_restart(env.home.path(), next_rt, after);
        assert!(third.injections().host.pending().all().is_empty());
        assert_eq!(receipt_status(&third, &id_ro, c_ro), Some(ReceiptStatus::Failed));
        assert_eq!(restart_notices(&third_paths, &id_ro).len(), 1);
        third_rt.shutdown_timeout(Duration::from_secs(5));
    } else {
        next_rt.shutdown_timeout(Duration::from_secs(5));
    }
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
        providers
            .injections()
            .host
            .note_waiting(Source::Agy, &archived_id, &q_arch, "stale archived agy");

        let q_miss = claim_web(&providers, c_miss, missing_id);
        providers
            .injections()
            .host
            .note_waiting(Source::Agy, missing_id, &q_miss, "stale deleted agy");

        let sent_id = start_in(&providers, &env.work, "sent session", &SendOptions::default()).await;
        wait_turn_done(&providers, &sent_id, 2, &env.log).await;
        let q_sent = claim_web(&providers, c_sent, &sent_id);
        providers
            .injections()
            .host
            .receipts()
            .mark(&q_sent, ReceiptStatus::Sent, &sent_id, droppen_provider::receipts::now_ms());
        providers
            .injections()
            .host
            .note_waiting(Source::Agy, &sent_id, &q_sent, "already sent agy");
        (providers, archived_id, sent_id, archived_path, active_path, archived_bytes_before)
    });

    let (next_rt, paths, after) = crash_and_restart(env.home.path(), rt, providers);
    assert!(after.injections().host.pending().all().is_empty());
    assert_eq!(
        std::fs::read(&archived_path).expect("read archived after"),
        archived_bytes_before,
        "archived transcript must be byte-for-byte unchanged"
    );
    assert!(!active_path.exists(), "must never recreate an active transcript beside an archived one");
    assert!(next_rt.block_on(agy_store(&paths).locate_flat(missing_id)).is_none());
    assert_eq!(receipt_status(&after, &archived_id, c_arch), Some(ReceiptStatus::Failed));
    assert_eq!(receipt_status(&after, missing_id, c_miss), Some(ReceiptStatus::Failed));
    assert_eq!(
        receipt_status(&after, &sent_id, c_sent),
        Some(ReceiptStatus::Sent),
        "sent receipt must stay sent"
    );
    let sent_notices = restart_notices(&paths, &sent_id);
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
    assert!(sent_notices[0].contains("already sent agy"), "{}", sent_notices[0]);
    next_rt.shutdown_timeout(Duration::from_secs(5));
}

#[test]
fn agy_no_false_notices_after_all_clean_and_error_endings_with_positive_control() {
    let env = AgyEnv::new(None);
    let rt = server_runtime();
    let (providers, clean_ids, del_file, id_ctrl) = rt.block_on(async {
        let (paths, accounts, providers) = setup_agy_providers(env.home.path());
        let mk_dir = |name: &str| {
            let d = env.home.path().join(name);
            std::fs::create_dir_all(&d).expect("dir");
            d
        };
        let d_normal = mk_dir("w-normal");
        let d_withdraw = mk_dir("w-withdraw");
        let d_stop = mk_dir("w-stop");
        let d_exit = mk_dir("w-exit");
        let d_switch_fail = mk_dir("w-switch-fail");
        let d_farch = mk_dir("w-farch");
        let d_del = mk_dir("w-del");
        let d_ctrl = mk_dir("w-ctrl");

        let id_normal = start_in(&providers, &d_normal, "normal turn", &SendOptions::default()).await;
        until("normal idle", || {
            agy(&providers)
                .run()
                .resident(&id_normal)
                .is_some_and(|s| s.phase == droppen_provider::Phase::Idle)
        })
        .await;

        let id_withdraw = start_in(&providers, &d_withdraw, "HOLD_TURN wd", &SendOptions::default()).await;
        until("wd active", || {
            agy(&providers)
                .run()
                .resident(&id_withdraw)
                .is_some_and(|s| s.phase == droppen_provider::Phase::Working)
        })
        .await;
        send(
            &providers,
            &id_withdraw,
            "drop me",
            &SendOptions {
                message_id: Some("aq-wd".into()),
                ..SendOptions::default()
            },
        )
        .await
        .expect("q");
        assert_eq!(agy(&providers).run().drop_queued(&id_withdraw, "aq-wd").await, QueueOutcome::Done);
        std::fs::write(d_withdraw.join("release_turn"), b"1").expect("release");
        until("wd idle", || {
            agy(&providers)
                .run()
                .resident(&id_withdraw)
                .is_some_and(|s| s.phase == droppen_provider::Phase::Idle)
        })
        .await;

        let id_stop = start_in(&providers, &d_stop, "HOLD_TURN stop", &SendOptions::default()).await;
        until("stop active", || {
            agy(&providers)
                .run()
                .resident(&id_stop)
                .is_some_and(|s| s.phase == droppen_provider::Phase::Working)
        })
        .await;
        send(
            &providers,
            &id_stop,
            "queued before double stop",
            &SendOptions {
                message_id: Some("aq-stop".into()),
                ..SendOptions::default()
            },
        )
        .await
        .expect("q");
        assert!(agy(&providers).run().interrupt(&id_stop));
        assert!(agy(&providers).run().interrupt(&id_stop));
        until("stop driver exited", || agy(&providers).run().resident(&id_stop).is_none()).await;

        let id_exit = start_in(&providers, &d_exit, "HOLD_TURN exit", &SendOptions::default()).await;
        until("exit active", || {
            agy(&providers)
                .run()
                .resident(&id_exit)
                .is_some_and(|s| s.phase == droppen_provider::Phase::Working)
        })
        .await;
        send(
            &providers,
            &id_exit,
            "queued before exit",
            &SendOptions {
                message_id: Some("aq-exit".into()),
                ..SendOptions::default()
            },
        )
        .await
        .expect("q");
        std::fs::write(d_exit.join("exit_turn"), b"1").expect("exit turn");
        until("exit driver exited", || agy(&providers).run().resident(&id_exit).is_none()).await;

        let acct_a = accounts.create("Acct A", AccountProvider::Agy, Credential::NativeLogin).await.expect("a");
        let acct_b = accounts.create("Acct B", AccountProvider::Agy, Credential::NativeLogin).await.expect("b");
        let id_switch = start_in(
            &providers,
            &d_switch_fail,
            "HOLD_TURN sw",
            &SendOptions {
                account: AccountChoice::Account(acct_a.id),
                ..SendOptions::default()
            },
        )
        .await;
        until("sw active", || {
            agy(&providers)
                .run()
                .resident(&id_switch)
                .is_some_and(|s| s.phase == droppen_provider::Phase::Working)
        })
        .await;
        std::fs::write(d_switch_fail.join("fail_spawn"), b"1").expect("fail spawn");
        send(
            &providers,
            &id_switch,
            "switch account fails",
            &SendOptions {
                message_id: Some("aq-sw1".into()),
                account: AccountChoice::Account(acct_b.id),
                ..SendOptions::default()
            },
        )
        .await
        .expect("q1");
        send(
            &providers,
            &id_switch,
            "behind failed switch",
            &SendOptions {
                message_id: Some("aq-sw2".into()),
                ..SendOptions::default()
            },
        )
        .await
        .expect("q2");
        std::fs::write(d_switch_fail.join("release_turn"), b"1").expect("release");
        until("switch driver exited", || agy(&providers).run().resident(&id_switch).is_none()).await;

        let id_farch = start_in(&providers, &d_farch, "HOLD_TURN farch", &SendOptions::default()).await;
        until("farch active", || {
            agy(&providers)
                .run()
                .resident(&id_farch)
                .is_some_and(|s| s.phase == droppen_provider::Phase::Working)
        })
        .await;
        send(
            &providers,
            &id_farch,
            "queued before farch",
            &SendOptions {
                message_id: Some("aq-fa".into()),
                ..SendOptions::default()
            },
        )
        .await
        .expect("q");
        assert!(agy(&providers).run().interrupt(&id_farch));
        assert_eq!(agy(&providers).run().drop_queued(&id_farch, "aq-fa").await, QueueOutcome::Done);
        std::fs::write(d_farch.join("release_turn"), b"1").expect("release");
        until("farch idle", || {
            agy(&providers)
                .run()
                .resident(&id_farch)
                .is_some_and(|s| s.phase == droppen_provider::Phase::Idle)
        })
        .await;
        agy(&providers).run().archive(providers.gate(), &id_farch).await.expect("archived");

        let id_del = start_in(&providers, &d_del, "delete me", &SendOptions::default()).await;
        until("del idle", || {
            agy(&providers)
                .run()
                .resident(&id_del)
                .is_some_and(|s| s.phase == droppen_provider::Phase::Idle)
        })
        .await;
        let del_file = agy_store(&paths).locate_flat(&id_del).await.expect("del file");
        std::fs::remove_file(&del_file).expect("delete transcript");

        assert!(
            providers.injections().host.pending().all().is_empty(),
            "all settled paths must leave 0 pending rows"
        );

        let id_ctrl = start_in(&providers, &d_ctrl, "HOLD_TURN ctrl", &SendOptions::default()).await;
        until("ctrl active", || {
            agy(&providers)
                .run()
                .resident(&id_ctrl)
                .is_some_and(|s| s.phase == droppen_provider::Phase::Working)
        })
        .await;
        send(&providers, &id_ctrl, "agy control waiting message", &SendOptions::default())
            .await
            .expect("ctrl q");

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
fn agy_transcript_append_failure_retains_pending_row_and_reports_after_restart() {
    let env = AgyEnv::new(None);
    let rt = server_runtime();
    let c_prep = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbc1";
    let c_wait = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbc2";
    let (providers, id) = rt.block_on(async {
        let (paths, _accounts, providers) = setup_agy_providers(env.home.path());
        std::fs::write(env.work.join("hold_config"), b"").expect("hold_config");
        let id = start_in(&providers, &env.work, "HOLD_TURN initial", &SendOptions::default()).await;
        until("initial hold active", || {
            !env.log_events("prompt").is_empty()
                && agy(&providers)
                    .run()
                    .resident(&id)
                    .is_some_and(|s| s.phase == droppen_provider::Phase::Working)
        })
        .await;

        let q_prep = claim_web(&providers, c_prep, &id);
        let sent_prep = send(
            &providers,
            &id,
            "agy preparing on crash",
            &SendOptions {
                message_id: Some(q_prep.clone()),
                model: Some("claude-sonnet-4-6".into()),
                ..SendOptions::default()
            },
        )
        .await
        .expect("prep sent");
        assert!(sent_prep.queued);

        let q_wait = claim_web(&providers, c_wait, &id);
        let sent_wait = send(
            &providers,
            &id,
            "agy queued behind preparing",
            &SendOptions {
                message_id: Some(q_wait.clone()),
                ..SendOptions::default()
            },
        )
        .await
        .expect("wait sent");
        assert!(sent_wait.queued);

        std::fs::write(env.work.join("release_turn"), b"").expect("release_turn");
        until("set_config_option asked", || !env.log_events("set_config_option").is_empty()).await;

        let transcript_path = agy_store(&paths).locate_flat(&id).await.expect("transcript");
        let (r1, rel1) = droppen_acp::testing::intercept_append(&transcript_path, "error");
        let (r2, rel2) = droppen_acp::testing::intercept_append(&transcript_path, "error");

        let pid = env.log_events("open").last().and_then(|e| e["pid"].as_i64()).expect("agy pid") as libc::pid_t;
        // SAFETY: `pid` is the fake `agy acp` child spawned by this test.
        unsafe {
            libc::kill(pid, libc::SIGKILL);
        }

        // First error append: `finish_failed` for the preparing message.
        tokio::time::timeout(Duration::from_secs(10), r1)
            .await
            .expect("reached finish_failed append")
            .expect("intercept 1 open");
        assert_eq!(
            receipt_status(&providers, &id, c_prep),
            Some(ReceiptStatus::Queued),
            "preparing receipt must not be marked failed before transcript error is written"
        );
        let mid1: Vec<String> = providers.injections().host.pending().all().into_iter().map(|(q, _)| q).collect();
        assert!(mid1.contains(&q_prep), "preparing row must remain before append finishes: {mid1:?}");
        rel1.send(false).expect("release 1");

        // Second error append: `append_dropped_queue_error` for the queued message.
        tokio::time::timeout(Duration::from_secs(10), r2)
            .await
            .expect("reached dropped-queue append")
            .expect("intercept 2 open");
        assert_eq!(
            receipt_status(&providers, &id, c_wait),
            Some(ReceiptStatus::Queued),
            "queued receipt must not be marked failed before transcript error is written"
        );
        let mid2: Vec<String> = providers.injections().host.pending().all().into_iter().map(|(q, _)| q).collect();
        assert!(mid2.contains(&q_wait), "queued row must remain before append finishes: {mid2:?}");
        rel2.send(false).expect("release 2");

        until("agy driver exited", || agy(&providers).run().resident(&id).is_none()).await;

        assert_eq!(receipt_status(&providers, &id, c_prep), Some(ReceiptStatus::Failed));
        assert_eq!(receipt_status(&providers, &id, c_wait), Some(ReceiptStatus::Failed));
        let left: Vec<String> = providers.injections().host.pending().all().into_iter().map(|(q, _)| q).collect();
        assert!(left.contains(&q_prep), "failed append must retain preparing pending row: {left:?}");
        assert!(left.contains(&q_wait), "failed append must retain queued pending row: {left:?}");

        (providers, id)
    });

    let (next_rt, paths, after) = crash_and_restart(env.home.path(), rt, providers);
    assert!(after.injections().host.pending().all().is_empty());
    assert_eq!(receipt_status(&after, &id, c_prep), Some(ReceiptStatus::Failed));
    assert_eq!(receipt_status(&after, &id, c_wait), Some(ReceiptStatus::Failed));
    let notices = restart_notices(&paths, &id);
    assert_eq!(notices.len(), 1, "startup recovery must report untold failed rows: {notices:?}");
    assert!(notices[0].contains("found 1 message that may have already started"), "{}", notices[0]);
    assert!(notices[0].contains("agy preparing on crash"), "{}", notices[0]);
    assert!(notices[0].contains("found 1 message that was never sent"), "{}", notices[0]);
    assert!(notices[0].contains("agy queued behind preparing"), "{}", notices[0]);
    next_rt.shutdown_timeout(Duration::from_secs(5));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agy_prompt_failure_marks_failed_before_next_respawn_and_preserves_sent_turns() {
    let env = AgyEnv::new(None);
    let (paths, _accounts, providers) = setup_agy_providers(env.home.path());
    let id = start_in(&providers, &env.work, "initial", &SendOptions::default()).await;
    wait_turn_done(&providers, &id, 1, &env.log).await;

    // Part 1: a turn already handed to `conn.prompt` (`Sent`) that later ends in
    // an error must stay `Sent` and never be flipped to `Failed`.
    let c_sent = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbd0";
    let q_sent = claim_web(&providers, c_sent, &id);
    send(
        &providers,
        &id,
        "FAIL_SENT_TURN",
        &SendOptions {
            message_id: Some(q_sent),
            ..SendOptions::default()
        },
    )
    .await
    .expect("sent failing turn");
    until("sent failing turn finished", || {
        env.log_events("prompt").len() >= 2
            && agy(&providers)
                .run()
                .resident(&id)
                .is_some_and(|s| s.phase == droppen_provider::Phase::Idle)
    })
    .await;
    assert_eq!(
        receipt_status(&providers, &id, c_sent),
        Some(ReceiptStatus::Sent),
        "an already-sent turn ending in error must remain Sent"
    );
    assert!(providers.injections().host.pending().all().is_empty());

    // Part 2: when `conn.prompt` itself fails because the child already died,
    // message A is marked Failed right after its error is written — before B's
    // slow respawn (`session/load`) finishes.
    send(&providers, &id, "HOLD_TURN", &SendOptions::default()).await.expect("hold");
    until("hold turn active", || {
        env.log_events("prompt").len() >= 3
            && agy(&providers)
                .run()
                .resident(&id)
                .is_some_and(|s| s.phase == droppen_provider::Phase::Working)
    })
    .await;

    let c_a = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbd1";
    let q_a = claim_web(&providers, c_a, &id);
    let sent_a = send(
        &providers,
        &id,
        "message A hits dead stdin",
        &SendOptions {
            message_id: Some(q_a.clone()),
            ..SendOptions::default()
        },
    )
    .await
    .expect("queue A");
    assert!(sent_a.queued);

    let c_b = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbd2";
    let q_b = claim_web(&providers, c_b, &id);
    let sent_b = send(
        &providers,
        &id,
        "message B needs slow respawn",
        &SendOptions {
            message_id: Some(q_b.clone()),
            permission: Some("turbo".into()),
            ..SendOptions::default()
        },
    )
    .await
    .expect("queue B");
    assert!(sent_b.queued);

    std::fs::write(env.work.join("hold_load"), b"").expect("hold_load");
    let transcript_path = agy_store(&paths).locate_flat(&id).await.expect("transcript");
    let (user_reached, user_release) = droppen_acp::testing::intercept_append(&transcript_path, "user");

    std::fs::write(env.work.join("release_turn"), b"").expect("release_turn");
    tokio::time::timeout(Duration::from_secs(10), user_reached)
        .await
        .expect("reached user append for A")
        .expect("user intercept open");

    let pid = env.log_events("open").last().and_then(|e| e["pid"].as_i64()).expect("agy pid") as libc::pid_t;
    // SAFETY: `pid` is the fake `agy acp` child spawned by this test.
    unsafe {
        libc::kill(pid, libc::SIGKILL);
    }
    wait_child_exited(pid).await;
    user_release.send(true).expect("release user append");

    // Wait until B's respawn has reached `session/load` and is blocked on `hold_load`.
    until("B respawn started session/load", || {
        env.log_events("open").iter().any(|e| e["method"] == "session/load")
    })
    .await;

    assert_eq!(
        receipt_status(&providers, &id, c_a),
        Some(ReceiptStatus::Failed),
        "A's receipt must flip to Failed before B's respawn finishes"
    );
    let pending_ids: Vec<String> = providers.injections().host.pending().all().into_iter().map(|(q, _)| q).collect();
    assert!(!pending_ids.contains(&q_a), "A's pending row must already be cleared: {pending_ids:?}");
    assert!(
        pending_ids.contains(&q_b),
        "B's pending row must remain while respawning: {pending_ids:?}"
    );

    std::fs::remove_file(env.work.join("hold_load")).expect("release load");
    until("B completed on respawned process", || {
        receipt_status(&providers, &id, c_b) == Some(ReceiptStatus::Sent) && providers.injections().host.pending().all().is_empty()
    })
    .await;
}

#[test]
fn agy_user_append_failure_retains_pending_row_and_reports_may_have_started_after_restart() {
    let env = AgyEnv::new(None);
    let rt = server_runtime();
    let client_id = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbe1";
    let (providers, id) = rt.block_on(async {
        let (paths, _accounts, providers) = setup_agy_providers(env.home.path());
        let id = start_in(&providers, &env.work, "initial", &SendOptions::default()).await;
        wait_turn_done(&providers, &id, 1, &env.log).await;

        let transcript_path = agy_store(&paths).locate_flat(&id).await.expect("transcript");
        let (reached, release) = droppen_acp::testing::intercept_append(&transcript_path, "user");

        let qid = claim_web(&providers, client_id, &id);
        let sent = send(
            &providers,
            &id,
            "agy user write fails during shutdown",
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
            env.log_events("prompt")
                .iter()
                .any(|e| e["text"].as_str() == Some("agy user write fails during shutdown"))
                && receipt_status(&providers, &id, client_id) == Some(ReceiptStatus::Sent)
        })
        .await;
        let left: Vec<String> = providers.injections().host.pending().all().into_iter().map(|(q, _)| q).collect();
        assert_eq!(left, vec![qid], "failed user append must retain pending row even after Sent");
        (providers, id)
    });

    let (next_rt, paths, after) = crash_and_restart(env.home.path(), rt, providers);
    assert!(after.injections().host.pending().all().is_empty());
    assert_eq!(
        receipt_status(&after, &id, client_id),
        Some(ReceiptStatus::Sent),
        "startup recovery must keep receipt Sent"
    );
    let notices = restart_notices(&paths, &id);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("found 1 message that may have already started"), "{}", notices[0]);
    assert!(notices[0].contains("agy user write fails during shutdown"), "{}", notices[0]);
    next_rt.shutdown_timeout(Duration::from_secs(5));
}
