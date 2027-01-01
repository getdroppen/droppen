use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};

use droppen_base::procs::ProcessInfo;
use droppen_provider::children::{ChildProcess, ProcessTableCache};
use droppen_provider::idle_exit::ChildGuardOutcome;
use droppen_provider::{ArchiveCleanup, ArchiveRefusal, QueueAt};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

use super::*;
use crate::resident::tests::Capture;

const FAKE_PID: u32 = 42_000;
const EXPECTED_ARCHIVE_DELIVER_ERR: &str = "Claude session is being archived; unarchive it before sending a message";

struct TestDriver {
    _home: tempfile::TempDir,
    registry: Arc<ClaudeCodeRuns>,
    _providers: Arc<droppen_provider::ProviderRegistry>,
    driver: Driver,
    peer_rx: mpsc::UnboundedReceiver<String>,
    peer_task: tokio::task::JoinHandle<()>,
}

impl Drop for TestDriver {
    fn drop(&mut self) {
        self.peer_task.abort();
    }
}

impl TestDriver {
    async fn new() -> Self {
        Self::with_process_cache(ProcessTableCache::with_lister(Arc::new(|| Box::pin(async { Some(Vec::new()) })))).await
    }

    async fn with_process_cache(process_cache: ProcessTableCache) -> Self {
        let home = tempfile::tempdir().expect("tempdir");
        let (injections, registry) = test_harness::registry_with_retire_opts(
            home.path(),
            Duration::from_secs(3600),
            Duration::from_secs(3600),
            Duration::from_secs(3600),
            test_harness::NEVER_SETTLES,
            Duration::from_secs(3600),
            None,
            CLOSE_GRACE,
            RETIRE_TERM_GRACE,
            DEFAULT_STALE_ARCHIVED,
            BOOT_RETIRE_CONCURRENCY,
            process_cache,
            [Duration::from_millis(30); 3],
        );
        let providers = droppen_provider::ProviderRegistry::new(injections.clone(), |providers, injections| {
            providers.register(Arc::new(ClaudeCode::on(registry.clone(), injections)));
        });

        let sidecars = Sidecars::new(registry.host.shim_dir.clone(), "cmd-under-test");
        sidecars.prepare().expect("prepare sidecars");
        let listener = tokio::net::UnixListener::bind(sidecars.socket()).expect("bind fake shim");
        let (peer_tx, peer_rx) = mpsc::unbounded_channel();
        let peer_task = tokio::spawn(async move {
            let Ok((stream, _)) = listener.accept().await else { return };
            let (read, mut write) = stream.into_split();
            let mut reader = tokio::io::BufReader::new(read);
            let mut cursor = String::new();
            if reader.read_line(&mut cursor).await.is_err() {
                return;
            }
            let hello = format!("{{\"shim_hello\":{{\"claude_pid\":{FAKE_PID},\"total\":0}}}}\n");
            if write.write_all(hello.as_bytes()).await.is_err() || write.flush().await.is_err() {
                return;
            }
            let _keep_write = write;
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let _ = peer_tx.send(line.trim_end_matches('\n').to_string());
                    }
                }
            }
        });

        let link = shim::connect_in_process(sidecars.socket()).await.expect("connect fake shim");
        let bin = home.path().join("bin");
        let spawns = home.path().join("spawns.txt");
        let after = home.path().join("after.log");
        std::fs::create_dir_all(&bin).expect("bin dir");

        registry.host.journal.add(runs::RunRecord {
            run_id: "record-under-test".to_string(),
            source: Source::Claude,
            session_id: test_harness::SESSION.to_string(),
            cwd: None,
            cli_pid: link.claude_pid(),
            started_at: iso8601(SystemTime::now()),
            pid_token: None,
            resident: true,
            shim: Some(sidecars.id().to_string()),
            payload: ClaudeRun {
                fingerprint: Some(Fingerprint::default()),
                turn_at: None,
                queued: Vec::new(),
                hold: None,
            },
        });

        let shared = Arc::new(Mutex::new(ResidentState {
            phase: Phase::Idle,
            stalled: false,
            queued: 0,
            queued_messages: Vec::new(),
            background: 0,
            tasks: Vec::new(),
            awaiting_background: false,
            turn_started_at: None,
            question: None,
            permission: None,
            model: None,
            turbo: None,
            permission_mode: None,
            requested_permission_mode: None,
            scheduled: Some(0),
        }));
        let (tx, rx) = mpsc::unbounded_channel();
        let default_recipe = test_harness::recipe(&bin, &spawns, &after, Fingerprint::default());

        let driver = Driver {
            runs: registry.clone(),
            id: test_harness::SESSION.to_string(),
            cwd: Some(bin),
            started_at_wall: Some(SystemTime::now()),
            sidecars,
            link,
            record: "record-under-test".to_string(),
            live: Some(Fingerprint::default()),
            cli_permission: None,
            switch: PermissionSwitch::default(),
            recipe: Some(default_recipe),
            tx,
            rx,
            shared,
            lease: providers.gate().empty_lease(),
            queue: VecDeque::new(),
            delivered_ahead: VecDeque::new(),
            absorb: AbsorbWatch::default(),
            turn: None,
            ready: true,
            heard: Instant::now(),
            replaying: false,
            replay_open: false,
            replay_marked: false,
            pending_turn: None,
            idle_since: None,
            idle_guard: droppen_provider::idle_exit::IdleChildGuard::new(false),
            seq: 0,
            fatal: None,
            background: BackgroundTasks::default(),
            scheduled: ScheduledTasks::default(),
            awaiting_background: false,
            awaiting_since: None,
            deaths: VecDeque::new(),
            rung: 0,
            recovering: false,
            retiring: false,
            retire_reason: None,
            retire_stage: RetireStage::None,
            retire_deadline: None,
            retire_permit: None,
            boot_retire_waiter: None,
            retire_cleanup: ArchiveCleanup::default(),
            retire_child_targets: Vec::new(),
            retire_claude_pid: 0,
            parked_deliveries: Vec::new(),
            retire_waiters: Vec::new(),
            archived_at_attach: false,
            limit_hint: limits::HintSlot::default(),
            ahead_noted: None,
            hold: None,
            asked: Vec::new(),
            pending_permissions: Vec::new(),
            replay_asked: Vec::new(),
            replay_permissions: Vec::new(),
            replay_declines: Vec::new(),
            replay_gapped: false,
            draft: registry.draft_writer(test_harness::SESSION),
            phase_moved: std::sync::atomic::AtomicBool::new(false),
            pending_slash_model: None,
            mcp_lease: None,
            mcp_refresh: false,
        };

        TestDriver {
            _home: home,
            registry,
            _providers: providers,
            driver,
            peer_rx,
            peer_task,
        }
    }

    fn pending(&self, text: &str) -> Pending {
        self.pending_with_account(text, None)
    }

    fn pending_with_account(&self, text: &str, account: Option<&str>) -> Pending {
        let fp = Fingerprint {
            account: account.map(str::to_owned),
            ..Fingerprint::default()
        };
        let recipe = test_harness::recipe(
            &self._home.path().join("bin"),
            &self._home.path().join("spawns.txt"),
            &self._home.path().join("after.log"),
            fp,
        );
        Pending::new(text, recipe)
    }

    fn journal_payload(&self) -> ClaudeRun {
        self.registry
            .host
            .journal
            .read()
            .into_iter()
            .find(|r| r.run_id == "record-under-test")
            .expect("journal record exists")
            .decode::<ClaudeRun>()
            .expect("decode ClaudeRun")
            .payload
    }

    fn shared_state(&self) -> ResidentState {
        self.driver.shared.lock().expect("shared mirror").clone()
    }

    fn install_active_turn(&mut self, at: u64) {
        let run = self.driver.open_turn();
        let seq = self.driver.seq;
        self.driver.turn = Some(Turn {
            run,
            at,
            seq,
            ladder: None,
            provisional: false,
            rotation_attempt: 0,
            asked_at_ms: None,
        });
    }

    async fn recv_peer_line(&mut self) -> String {
        tokio::time::timeout(Duration::from_secs(2), self.peer_rx.recv())
            .await
            .expect("timed out waiting for fake shim line")
            .expect("fake shim channel closed")
    }

    async fn assert_no_peer_lines(&mut self) {
        tokio::task::yield_now().await;
        assert!(self.peer_rx.try_recv().is_err(), "expected no lines written to fake shim");
    }
}

fn sample_hold(account: &str) -> Hold {
    Hold {
        account: account.to_string(),
        label: format!("Label {account}"),
        class: LimitClass::Session,
        scope: "all".to_string(),
        until_ms: None,
        switches: 0,
        continue_failed: false,
    }
}

fn sample_question(id: &str) -> OpenQuestion {
    OpenQuestion {
        request_id: id.to_string(),
        tool_use_id: Some("toolu_q".to_string()),
        questions: serde_json::json!([]),
    }
}

fn sample_permission(id: &str) -> OpenPermission {
    OpenPermission {
        request_id: id.to_string(),
        tool_use_id: Some("toolu_p".to_string()),
        tool_name: "Bash".to_string(),
        input: serde_json::json!({}),
        reason: None,
        permission_suggestions: None,
        options: Vec::new(),
    }
}

fn observe_active_cron(scheduled: &mut ScheduledTasks, tool_use_id: &str, job_id: &str, human_schedule: &str) {
    scheduled.observe(&serde_json::json!({
        "type": "assistant",
        "message": {
            "role": "assistant",
            "content": [{
                "type": "tool_use",
                "id": tool_use_id,
                "name": "CronCreate",
                "input": { "cron": "*/5 * * * *", "recurring": true }
            }]
        }
    }));
    scheduled.observe(&serde_json::json!({
        "type": "user",
        "tool_use_result": { "id": job_id, "humanSchedule": human_schedule },
        "message": {
            "role": "user",
            "content": [{
                "type": "tool_result",
                "tool_use_id": tool_use_id,
                "content": "scheduled"
            }]
        }
    }));
}

fn observe_active_wakeup(scheduled: &mut ScheduledTasks, tool_use_id: &str) {
    scheduled.observe(&serde_json::json!({
        "type": "assistant",
        "message": {
            "role": "assistant",
            "content": [{
                "type": "tool_use",
                "id": tool_use_id,
                "name": "ScheduleWakeup",
                "input": { "delaySeconds": 120 }
            }]
        }
    }));
    scheduled.observe(&serde_json::json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": [{
                "type": "tool_result",
                "tool_use_id": tool_use_id,
                "content": "scheduled"
            }]
        }
    }));
}

/// Insert a `ScheduleWakeup` whose monotonic deadline has already elapsed while
/// remaining unpruned inside `scheduled` (`wakeup_until: Some(...)`).
async fn seed_expired_wakeup(scheduled: &mut ScheduledTasks) {
    let mut margin_ms = 15u64;
    let until = loop {
        let ts = chrono::DateTime::<chrono::Utc>::from(SystemTime::now() - Duration::from_secs(90) + Duration::from_millis(margin_ms)).to_rfc3339();
        let id = format!("tu-exp-{margin_ms}");
        scheduled.observe(&serde_json::json!({
            "type": "assistant",
            "message": {
                "role": "assistant",
                "content": [{
                    "type": "tool_use",
                    "id": id,
                    "name": "ScheduleWakeup",
                    "input": { "delaySeconds": 60 }
                }]
            }
        }));
        scheduled.observe(&serde_json::json!({
            "type": "user",
            "timestamp": ts,
            "message": {
                "role": "user",
                "content": [{
                    "type": "tool_result",
                    "tool_use_id": id,
                    "content": "scheduled"
                }]
            }
        }));
        if let Some(deadline) = scheduled.next_expiry(Instant::now()) {
            break deadline;
        }
        margin_ms *= 2;
        assert!(margin_ms <= 2_000, "failed to seed short-lived wakeup");
    };
    while Instant::now() < until {
        tokio::time::sleep_until(tokio::time::Instant::from_std(until)).await;
    }
    assert!(
        format!("{scheduled:?}").contains("wakeup_until: Some("),
        "expired wakeup must be stored before prune"
    );
    assert!(!scheduled.has_active(Instant::now()), "wakeup must already be expired");
}

struct WakeCallback(Box<dyn FnOnce() + Send>);

struct CallbackWaker {
    on_wake: Mutex<Option<WakeCallback>>,
}

impl Wake for CallbackWaker {
    fn wake(self: Arc<Self>) {
        let cb = self.on_wake.lock().expect("waker lock").take();
        if let Some(WakeCallback(cb)) = cb {
            cb();
        }
    }

    fn wake_by_ref(self: &Arc<Self>) {
        let cb = self.on_wake.lock().expect("waker lock").take();
        if let Some(WakeCallback(cb)) = cb {
            cb();
        }
    }
}

fn arm_waker<T>(rx: &mut tokio::sync::oneshot::Receiver<T>, on_wake: impl FnOnce() + Send + 'static) {
    let waker = Waker::from(Arc::new(CallbackWaker {
        on_wake: Mutex::new(Some(WakeCallback(Box::new(on_wake)))),
    }));
    let mut cx = Context::from_waker(&waker);
    assert!(
        matches!(std::pin::Pin::new(rx).poll(&mut cx), Poll::Pending),
        "oneshot receiver must be pending before command runs"
    );
}

// =================================================================== Deliver (retiring)

#[tokio::test]
async fn deliver_during_archive_retire_beats_timed_out_and_leaves_state_untouched() {
    for stage in [RetireStage::StdinClosed, RetireStage::TimedOut] {
        let mut td = TestDriver::new().await;
        let idle_mark = Instant::now();
        let hold = sample_hold("acct-a");
        let waiter = tokio::spawn(std::future::pending::<()>()).abort_handle();
        td.driver.retiring = true;
        td.driver.retire_reason = Some(RetireReason::Archive);
        td.driver.retire_stage = stage;
        td.driver.idle_since = Some(idle_mark);
        td.driver.set_hold(Some(hold.clone()));
        td.driver.boot_retire_waiter = Some(waiter);
        td.driver.idle_guard.note_async_guard_blocked();

        let (tx, rx) = tokio::sync::oneshot::channel();
        let pending = td.pending("blocked by archive");
        td.driver
            .on_command(Cmd::Deliver {
                pending: Box::new(pending),
                placement: Placement::default(),
                recorded: tx,
            })
            .await;

        assert_eq!(
            rx.await.expect("answered"),
            LandOutcome::Rejected(EXPECTED_ARCHIVE_DELIVER_ERR.to_string())
        );
        assert!(td.driver.parked_deliveries.is_empty());
        assert!(td.driver.queue.is_empty());
        assert_eq!(td.driver.idle_since, Some(idle_mark));
        assert_eq!(td.driver.hold, Some(hold.clone()));
        assert_eq!(td.journal_payload().hold, Some(hold));
        assert!(td.journal_payload().queued.is_empty());
        assert_eq!(td.shared_state().queued, 0);
        assert!(td.driver.boot_retire_waiter.is_some());
        assert!(matches!(
            td.driver.idle_guard.evaluate_children(Ok(Vec::new()), None),
            ChildGuardOutcome::ResetGrace
        ));
        td.assert_no_peer_lines().await;
    }
}

#[tokio::test]
async fn deliver_during_timed_out_non_archive_retire_rejects_immediately_with_signal_name() {
    for (reason, expected_sig) in [
        (RetireReason::Idle, "SIGTERM"),
        (RetireReason::AdoptedArchived, "SIGTERM"),
        (RetireReason::ApplySettings, "SIGKILL"),
    ] {
        let mut td = TestDriver::new().await;
        let idle_mark = Instant::now();
        let hold = sample_hold("acct-a");
        td.driver.retiring = true;
        td.driver.retire_reason = Some(reason);
        td.driver.retire_stage = RetireStage::TimedOut;
        td.driver.idle_since = Some(idle_mark);
        td.driver.set_hold(Some(hold.clone()));

        let (tx, rx) = tokio::sync::oneshot::channel();
        let pending = td.pending("after timeout");
        td.driver
            .on_command(Cmd::Deliver {
                pending: Box::new(pending),
                placement: Placement::default(),
                recorded: tx,
            })
            .await;

        let expected =
            format!("Claude session (pid {FAKE_PID}) did not stop after {expected_sig}; end pid {FAKE_PID} manually or retry once it exits");
        assert_eq!(rx.await.expect("answered"), LandOutcome::Rejected(expected));
        assert!(td.driver.parked_deliveries.is_empty());
        assert!(td.driver.queue.is_empty());
        assert_eq!(td.driver.idle_since, Some(idle_mark));
        assert_eq!(td.driver.hold, Some(hold));
        assert!(td.journal_payload().queued.is_empty());
        assert_eq!(td.shared_state().queued, 0);
        td.assert_no_peer_lines().await;
    }
}

#[tokio::test]
async fn deliver_during_non_archive_in_progress_retire_parks_without_mutating_queue_or_guards() {
    for (reason, stage) in [
        (RetireReason::Idle, RetireStage::StdinClosed),
        (RetireReason::Idle, RetireStage::SigtermSent),
        (RetireReason::ApplySettings, RetireStage::Killed),
        (RetireReason::AdoptedArchived, RetireStage::StdinClosed),
    ] {
        let mut td = TestDriver::new().await;
        let idle_mark = Instant::now();
        let hold = sample_hold("acct-a");
        let waiter = tokio::spawn(std::future::pending::<()>()).abort_handle();
        td.driver.retiring = true;
        td.driver.retire_reason = Some(reason);
        td.driver.retire_stage = stage;
        td.driver.idle_since = Some(idle_mark);
        td.driver.set_hold(Some(hold.clone()));
        td.driver.boot_retire_waiter = Some(waiter);
        td.driver.idle_guard.note_async_guard_blocked();

        let (tx, mut rx) = tokio::sync::oneshot::channel();
        let pending = td.pending("park me");
        td.driver
            .on_command(Cmd::Deliver {
                pending: Box::new(pending),
                placement: Placement {
                    at: QueueAt::Head,
                    interrupt: true,
                },
                recorded: tx,
            })
            .await;

        assert_eq!(td.driver.parked_deliveries.len(), 1);
        assert!(matches!(rx.try_recv(), Err(tokio::sync::oneshot::error::TryRecvError::Empty)));
        assert!(td.driver.queue.is_empty());
        assert_eq!(td.driver.idle_since, Some(idle_mark));
        assert_eq!(td.driver.hold, Some(hold.clone()));
        assert_eq!(td.journal_payload().hold, Some(hold));
        assert!(td.journal_payload().queued.is_empty());
        assert_eq!(td.shared_state().queued, 0);
        assert!(td.driver.boot_retire_waiter.is_some());
        assert!(matches!(
            td.driver.idle_guard.evaluate_children(Ok(Vec::new()), None),
            ChildGuardOutcome::ResetGrace
        ));
        td.assert_no_peer_lines().await;
    }
}

// =================================================================== Deliver (normal)

#[tokio::test]
async fn deliver_placements_count_delivered_ahead_and_interrupt_only_when_requested_with_turn() {
    let mut td = TestDriver::new().await;
    td.install_active_turn(77);
    td.driver.delivered_ahead.push_back(td.pending("steered-1"));
    td.driver.delivered_ahead.push_back(td.pending("steered-2"));
    td.driver.queue.push_back(td.pending("queued-0"));

    // 1. Tail placement: index 1 -> position = 2 + 1 + 1 = 4, interrupted = false.
    let (tx_tail, rx_tail) = tokio::sync::oneshot::channel();
    let msg_tail = td.pending("tail-msg");
    td.driver
        .on_command(Cmd::Deliver {
            pending: Box::new(msg_tail),
            placement: Placement {
                at: QueueAt::Tail,
                interrupt: false,
            },
            recorded: tx_tail,
        })
        .await;
    assert_eq!(
        rx_tail.await.expect("tail reply"),
        LandOutcome::Landed(Landed {
            position: 4,
            interrupted: false,
        })
    );
    assert_eq!(td.driver.queue[1].text, "tail-msg");
    assert!(td.driver.turn.as_ref().expect("turn").ladder.is_none());
    td.assert_no_peer_lines().await;

    // 2. Head placement without interrupt: index 0 -> position = 2 + 0 + 1 = 3, interrupted = false.
    let (tx_head, rx_head) = tokio::sync::oneshot::channel();
    let msg_head = td.pending("head-msg");
    td.driver
        .on_command(Cmd::Deliver {
            pending: Box::new(msg_head),
            placement: Placement {
                at: QueueAt::Head,
                interrupt: false,
            },
            recorded: tx_head,
        })
        .await;
    assert_eq!(
        rx_head.await.expect("head reply"),
        LandOutcome::Landed(Landed {
            position: 3,
            interrupted: false,
        })
    );
    assert_eq!(td.driver.queue[0].text, "head-msg");
    assert!(td.driver.turn.as_ref().expect("turn").ladder.is_none());
    td.assert_no_peer_lines().await;

    // 3. Head + interrupt with active turn: index 0 -> position = 3, interrupted = true.
    let (tx_int, rx_int) = tokio::sync::oneshot::channel();
    let msg_int = td.pending("urgent-msg");
    td.driver
        .on_command(Cmd::Deliver {
            pending: Box::new(msg_int),
            placement: Placement {
                at: QueueAt::Head,
                interrupt: true,
            },
            recorded: tx_int,
        })
        .await;
    assert_eq!(
        rx_int.await.expect("interrupt reply"),
        LandOutcome::Landed(Landed {
            position: 3,
            interrupted: true,
        })
    );
    let queue_texts: Vec<&str> = td.driver.queue.iter().map(|p| p.text.as_str()).collect();
    assert_eq!(queue_texts, vec!["urgent-msg", "head-msg", "queued-0", "tail-msg"]);
    assert_eq!(td.driver.turn.as_ref().expect("turn").ladder, Some(0));
    assert!(td.driver.turn.as_ref().expect("turn").run.state.lock().expect("run").interrupted);
    let line = td.recv_peer_line().await;
    assert!(
        line.contains("\"subtype\":\"interrupt\""),
        "expected interrupt control request, got {line}"
    );

    // Mirror and journal both carry delivered_ahead followed by queue in exact order.
    let shared = td.shared_state();
    assert_eq!(shared.queued, 6);
    let mirror_texts: Vec<&str> = shared.queued_messages.iter().map(|m| m.text.as_str()).collect();
    assert_eq!(
        mirror_texts,
        vec!["steered-1", "steered-2", "urgent-msg", "head-msg", "queued-0", "tail-msg"]
    );
    let payload = td.journal_payload();
    assert_eq!(payload.turn_at, Some(77));
    let journal_texts: Vec<&str> = payload.queued.iter().map(|m| m.text.as_str()).collect();
    assert_eq!(
        journal_texts,
        vec!["steered-1", "steered-2", "urgent-msg", "head-msg", "queued-0", "tail-msg"]
    );
}

#[tokio::test]
async fn deliver_tail_placement_with_interrupt_still_interrupts_active_turn() {
    let mut td = TestDriver::new().await;
    td.install_active_turn(7);
    let existing = td.pending("first");
    td.driver.queue.push_back(existing);
    let (tx, rx) = tokio::sync::oneshot::channel();
    let pending = Box::new(td.pending("last"));
    td.driver
        .on_command(Cmd::Deliver {
            pending,
            placement: Placement {
                at: QueueAt::Tail,
                interrupt: true,
            },
            recorded: tx,
        })
        .await;

    assert_eq!(
        rx.await.expect("answered"),
        LandOutcome::Landed(Landed {
            position: 2,
            interrupted: true,
        })
    );
    assert_eq!(td.driver.turn.as_ref().expect("turn").ladder, Some(0));
    assert!(td.recv_peer_line().await.contains("\"subtype\":\"interrupt\""));
}

#[tokio::test]
async fn deliver_interrupt_without_active_turn_reports_not_interrupted_and_does_not_arm_ladder() {
    let mut td = TestDriver::new().await;
    // Launching/replaying with no turn: `pump()` stops because `replaying == true`,
    // and `!ready` would cause `interrupt()` to open a synthetic turn if erroneously called.
    td.driver.ready = false;
    td.driver.replaying = true;

    let (tx, rx) = tokio::sync::oneshot::channel();
    let pending = td.pending("no turn to stop");
    td.driver
        .on_command(Cmd::Deliver {
            pending: Box::new(pending),
            placement: Placement {
                at: QueueAt::Head,
                interrupt: true,
            },
            recorded: tx,
        })
        .await;

    assert_eq!(
        rx.await.expect("answered"),
        LandOutcome::Landed(Landed {
            position: 1,
            interrupted: false,
        })
    );
    assert!(td.driver.turn.is_none());
    assert_eq!(td.driver.queue.len(), 1);
    assert_eq!(td.journal_payload().turn_at, None);
    assert_eq!(td.journal_payload().queued.len(), 1);
    td.assert_no_peer_lines().await;
}

#[tokio::test]
async fn deliver_clears_idle_clock_boot_waiter_async_guard_and_releases_hold_retargeting_queue() {
    let mut td = TestDriver::new().await;
    td.install_active_turn(11);
    td.driver.idle_since = Some(Instant::now());
    let waiter_task = tokio::spawn(std::future::pending::<()>());
    let waiter_abort = waiter_task.abort_handle();
    td.driver.boot_retire_waiter = Some(waiter_abort);
    td.driver.idle_guard.note_async_guard_blocked();
    td.driver.set_hold(Some(sample_hold("acct-old")));
    let existing = td.pending_with_account("held-msg", Some("acct-old"));
    td.driver.queue.push_back(existing);

    let (tx, rx) = tokio::sync::oneshot::channel();
    let newcomer = td.pending_with_account("newcomer", Some("acct-new"));
    td.driver
        .on_command(Cmd::Deliver {
            pending: Box::new(newcomer),
            placement: Placement::default(),
            recorded: tx,
        })
        .await;

    assert_eq!(
        rx.await.expect("answered"),
        LandOutcome::Landed(Landed {
            position: 2,
            interrupted: false,
        })
    );
    assert!(td.driver.idle_since.is_none());
    assert!(td.driver.boot_retire_waiter.is_none());
    assert!(waiter_task.await.is_err(), "boot_retire_waiter task must be aborted");
    assert!(matches!(
        td.driver.idle_guard.evaluate_children(Ok(Vec::new()), None),
        ChildGuardOutcome::Clear
    ));
    assert!(td.driver.hold.is_none());
    assert!(td.journal_payload().hold.is_none());
    assert_eq!(
        td.driver.queue[0].fingerprint.account.as_deref(),
        Some("acct-new"),
        "existing held message must be retargeted to newcomer's account"
    );
    assert_eq!(td.driver.queue[1].text, "newcomer");
}

#[tokio::test]
async fn deliver_ordering_publishes_and_journals_before_reply_and_reply_before_interrupt() {
    let mut td = TestDriver::new().await;
    td.install_active_turn(99);
    let shared_ref = td.driver.shared.clone();
    let host_ref = td.registry.host.clone();
    let run_ref = td.driver.turn.as_ref().expect("turn").run.clone();

    #[derive(Debug, PartialEq, Eq)]
    struct OrderingSnap {
        queued_mirror: usize,
        journal_queued: usize,
        turn_at: Option<u64>,
        run_interrupted: bool,
    }
    let snapshot: Arc<Mutex<Option<OrderingSnap>>> = Arc::new(Mutex::new(None));
    let snapshot_cb = snapshot.clone();

    let (tx, mut rx) = tokio::sync::oneshot::channel();
    arm_waker(&mut rx, move || {
        let queued_mirror = shared_ref.lock().expect("shared").queued;
        let payload = host_ref
            .journal
            .read()
            .into_iter()
            .find(|r| r.run_id == "record-under-test")
            .expect("record")
            .decode::<ClaudeRun>()
            .expect("decode")
            .payload;
        let run_interrupted = run_ref.state.lock().expect("run").interrupted;
        *snapshot_cb.lock().expect("snap") = Some(OrderingSnap {
            queued_mirror,
            journal_queued: payload.queued.len(),
            turn_at: payload.turn_at,
            run_interrupted,
        });
    });

    let pending = td.pending("ordered-interrupt");
    td.driver
        .on_command(Cmd::Deliver {
            pending: Box::new(pending),
            placement: Placement {
                at: QueueAt::Head,
                interrupt: true,
            },
            recorded: tx,
        })
        .await;

    let observed = snapshot.lock().expect("snap").take().expect("recorded.send must wake receiver");
    assert_eq!(
        observed,
        OrderingSnap {
            queued_mirror: 1,
            journal_queued: 1,
            turn_at: Some(99),
            run_interrupted: false,
        },
        "at recorded.send: publish and note_progress must have run, interrupt must NOT have run yet"
    );
    assert_eq!(
        rx.await.expect("answered"),
        LandOutcome::Landed(Landed {
            position: 1,
            interrupted: true,
        })
    );
    assert!(
        td.driver.turn.as_ref().expect("turn").run.state.lock().expect("run").interrupted,
        "interrupt must run after recorded.send"
    );
    let line = td.recv_peer_line().await;
    assert!(line.contains("\"subtype\":\"interrupt\""), "got {line}");
}

#[tokio::test]
async fn deliver_ordering_replies_before_pump_starts_turn() {
    let mut td = TestDriver::new().await;
    let shared_ref = td.driver.shared.clone();
    let host_ref = td.registry.host.clone();

    #[derive(Debug, PartialEq, Eq)]
    struct PumpSnap {
        phase: Phase,
        queued_mirror: usize,
        journal_queued: usize,
        turn_at: Option<u64>,
    }
    let snapshot: Arc<Mutex<Option<PumpSnap>>> = Arc::new(Mutex::new(None));
    let snapshot_cb = snapshot.clone();

    let (tx, mut rx) = tokio::sync::oneshot::channel();
    arm_waker(&mut rx, move || {
        let s = shared_ref.lock().expect("shared").clone();
        let payload = host_ref
            .journal
            .read()
            .into_iter()
            .find(|r| r.run_id == "record-under-test")
            .expect("record")
            .decode::<ClaudeRun>()
            .expect("decode")
            .payload;
        *snapshot_cb.lock().expect("snap") = Some(PumpSnap {
            phase: s.phase,
            queued_mirror: s.queued,
            journal_queued: payload.queued.len(),
            turn_at: payload.turn_at,
        });
    });

    let pending = td.pending("ordered-pump");
    td.driver
        .on_command(Cmd::Deliver {
            pending: Box::new(pending),
            placement: Placement::default(),
            recorded: tx,
        })
        .await;

    let observed = snapshot.lock().expect("snap").take().expect("recorded.send must wake receiver");
    assert_eq!(
        observed,
        PumpSnap {
            phase: Phase::Idle,
            queued_mirror: 1,
            journal_queued: 1,
            turn_at: None,
        },
        "at recorded.send: message must be published and journaled before pump pops it and starts a turn"
    );
    assert_eq!(
        rx.await.expect("answered"),
        LandOutcome::Landed(Landed {
            position: 1,
            interrupted: false,
        })
    );
    assert!(td.driver.turn.is_some(), "pump must have started the turn after replying");
    assert!(td.driver.queue.is_empty());
    assert_eq!(td.shared_state().phase, Phase::Working);
    let line = td.recv_peer_line().await;
    assert!(line.contains("ordered-pump"), "pump must have written prompt to stdin, got {line}");
}

#[tokio::test]
async fn deliver_with_dropped_recorded_receiver_still_keeps_message_in_queue() {
    // 1. With active turn and interrupt requested: message stays queued, journaled, and still interrupts.
    let mut td = TestDriver::new().await;
    td.install_active_turn(55);
    let (tx, rx) = tokio::sync::oneshot::channel();
    drop(rx);

    let pending = td.pending("caller-left");
    td.driver
        .on_command(Cmd::Deliver {
            pending: Box::new(pending),
            placement: Placement {
                at: QueueAt::Head,
                interrupt: true,
            },
            recorded: tx,
        })
        .await;

    assert_eq!(td.driver.queue.len(), 1);
    assert_eq!(td.driver.queue[0].text, "caller-left");
    assert_eq!(td.shared_state().queued, 1);
    assert_eq!(td.journal_payload().queued.len(), 1);
    assert_eq!(td.journal_payload().queued[0].text, "caller-left");
    assert_eq!(td.driver.turn.as_ref().expect("turn").ladder, Some(0));
    let line = td.recv_peer_line().await;
    assert!(line.contains("\"subtype\":\"interrupt\""), "got {line}");

    // 2. When idle: still pumps the message into claude even though recorded receiver is gone.
    let mut td_idle = TestDriver::new().await;
    let (tx2, rx2) = tokio::sync::oneshot::channel();
    drop(rx2);
    let pending2 = td_idle.pending("caller-left-idle");
    td_idle
        .driver
        .on_command(Cmd::Deliver {
            pending: Box::new(pending2),
            placement: Placement::default(),
            recorded: tx2,
        })
        .await;

    assert!(td_idle.driver.turn.is_some());
    assert!(td_idle.driver.queue.is_empty());
    let prompt_line = td_idle.recv_peer_line().await;
    assert!(prompt_line.contains("caller-left-idle"), "got {prompt_line}");
}

// =================================================================== Retire (closed ack)

#[tokio::test]
async fn retire_with_closed_ack_when_not_retiring_is_no_op_and_notes_drop() {
    let probes = Arc::new(AtomicUsize::new(0));
    let probes_cb = probes.clone();
    let cache = ProcessTableCache::with_lister(Arc::new(move || {
        probes_cb.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Some(Vec::new()) })
    }));
    let mut td = TestDriver::with_process_cache(cache).await;
    observe_active_cron(&mut td.driver.scheduled, "tu-1", "cron-1", "every 5 min");

    let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
    drop(ack_rx);
    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
    let dropped_before = td.registry.retire_dropped_closed();

    td.driver
        .on_command(Cmd::Retire {
            reason: RetireReason::Archive,
            ack: Some(ack_tx),
            done: Some(done_tx),
        })
        .await;

    assert_eq!(td.registry.retire_dropped_closed(), dropped_before + 1);
    assert!(!td.driver.retiring);
    assert_eq!(td.driver.retire_reason, None);
    assert_eq!(td.driver.retire_stage, RetireStage::None);
    assert!(td.driver.retire_waiters.is_empty());
    assert!(done_rx.await.is_err(), "done must be dropped unanswered");
    assert_eq!(td.driver.scheduled.active_count(Instant::now()), 1);
    assert_eq!(probes.load(Ordering::SeqCst), 0, "must not probe process table");
    td.assert_no_peer_lines().await;
}

#[tokio::test]
async fn retire_with_closed_ack_when_already_retiring_does_not_upgrade_drain_or_register() {
    for stage in [RetireStage::StdinClosed, RetireStage::TimedOut] {
        let mut td = TestDriver::new().await;
        td.driver.retiring = true;
        td.driver.retire_reason = Some(RetireReason::Idle);
        td.driver.retire_stage = stage;
        let (parked_tx, mut parked_rx) = tokio::sync::oneshot::channel();
        td.driver.parked_deliveries.push(parked_tx);

        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        drop(ack_rx);
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        let dropped_before = td.registry.retire_dropped_closed();

        td.driver
            .on_command(Cmd::Retire {
                reason: RetireReason::Archive,
                ack: Some(ack_tx),
                done: Some(done_tx),
            })
            .await;

        assert_eq!(td.registry.retire_dropped_closed(), dropped_before + 1);
        assert_eq!(td.driver.retire_reason, Some(RetireReason::Idle));
        assert_eq!(td.driver.parked_deliveries.len(), 1);
        assert!(matches!(parked_rx.try_recv(), Err(tokio::sync::oneshot::error::TryRecvError::Empty)));
        assert!(td.driver.retire_waiters.is_empty());
        assert!(done_rx.await.is_err(), "done must be dropped unanswered");
        td.assert_no_peer_lines().await;
    }
}

// =================================================================== Retire (already retiring)

#[tokio::test]
async fn retire_while_retiring_timed_out_beats_apply_settings_refusal_and_replies_only_once() {
    // 1. Both `ack` and `done`: ONLY `ack` receives `TimedOut` refusal, `done` is dropped.
    let mut td = TestDriver::new().await;
    td.driver.retiring = true;
    td.driver.retire_reason = Some(RetireReason::ApplySettings);
    td.driver.retire_stage = RetireStage::TimedOut;
    let (parked_tx, mut parked_rx) = tokio::sync::oneshot::channel();
    td.driver.parked_deliveries.push(parked_tx);

    let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
    td.driver
        .on_command(Cmd::Retire {
            reason: RetireReason::Archive,
            ack: Some(ack_tx),
            done: Some(done_tx),
        })
        .await;

    let expected_sigkill = ArchiveRefusal::Other(format!(
        "Claude session (pid {FAKE_PID}) did not stop after SIGKILL; end pid {FAKE_PID} manually or retry once it exits"
    ));
    assert_eq!(ack_rx.await.expect("ack"), Err(expected_sigkill.clone()));
    assert!(done_rx.await.is_err(), "done must not be answered when ack took the refusal");
    assert_eq!(td.driver.retire_reason, Some(RetireReason::ApplySettings));
    assert_eq!(td.driver.parked_deliveries.len(), 1);
    assert!(matches!(parked_rx.try_recv(), Err(tokio::sync::oneshot::error::TryRecvError::Empty)));
    assert!(td.driver.retire_waiters.is_empty());

    // 2. `ack: None, done: Some`: `done` receives the refusal.
    let (done_tx2, done_rx2) = tokio::sync::oneshot::channel();
    td.driver
        .on_command(Cmd::Retire {
            reason: RetireReason::Archive,
            ack: None,
            done: Some(done_tx2),
        })
        .await;
    assert_eq!(done_rx2.await.expect("done"), Err(expected_sigkill));
    assert!(td.driver.retire_waiters.is_empty());

    // 3. TimedOut during Idle retirement refuses non-Archive reason too with SIGTERM message.
    td.driver.retire_reason = Some(RetireReason::Idle);
    let (done_tx3, done_rx3) = tokio::sync::oneshot::channel();
    td.driver
        .on_command(Cmd::Retire {
            reason: RetireReason::Idle,
            ack: None,
            done: Some(done_tx3),
        })
        .await;
    let expected_sigterm = ArchiveRefusal::Other(format!(
        "Claude session (pid {FAKE_PID}) did not stop after SIGTERM; end pid {FAKE_PID} manually or retry once it exits"
    ));
    assert_eq!(done_rx3.await.expect("done"), Err(expected_sigterm));
}

#[tokio::test]
async fn retire_archive_while_applying_settings_refuses_ack_or_done_and_preserves_state() {
    let mut td = TestDriver::new().await;
    td.driver.retiring = true;
    td.driver.retire_reason = Some(RetireReason::ApplySettings);
    td.driver.retire_stage = RetireStage::StdinClosed;
    let (parked_tx, mut parked_rx) = tokio::sync::oneshot::channel();
    td.driver.parked_deliveries.push(parked_tx);

    // 1. Both ack and done: only ack gets Busy(ARCHIVE_WHILE_APPLYING_ERR).
    let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
    td.driver
        .on_command(Cmd::Retire {
            reason: RetireReason::Archive,
            ack: Some(ack_tx),
            done: Some(done_tx),
        })
        .await;
    assert_eq!(
        ack_rx.await.expect("ack"),
        Err(ArchiveRefusal::Busy(ARCHIVE_WHILE_APPLYING_ERR.to_string()))
    );
    assert!(done_rx.await.is_err(), "done must not also be answered");
    assert_eq!(td.driver.retire_reason, Some(RetireReason::ApplySettings));
    assert_eq!(td.driver.parked_deliveries.len(), 1);
    assert!(matches!(parked_rx.try_recv(), Err(tokio::sync::oneshot::error::TryRecvError::Empty)));
    assert!(td.driver.retire_waiters.is_empty());

    // 2. ack: None, done: Some -> done gets the refusal.
    let (done_tx2, done_rx2) = tokio::sync::oneshot::channel();
    td.driver
        .on_command(Cmd::Retire {
            reason: RetireReason::Archive,
            ack: None,
            done: Some(done_tx2),
        })
        .await;
    assert_eq!(
        done_rx2.await.expect("done"),
        Err(ArchiveRefusal::Busy(ARCHIVE_WHILE_APPLYING_ERR.to_string()))
    );
    assert!(td.driver.retire_waiters.is_empty());

    // 3. Non-Archive retire while ApplySettings is active attaches cleanly without refusal.
    let (ack_tx3, ack_rx3) = tokio::sync::oneshot::channel();
    let (done_tx3, mut done_rx3) = tokio::sync::oneshot::channel();
    td.driver
        .on_command(Cmd::Retire {
            reason: RetireReason::Idle,
            ack: Some(ack_tx3),
            done: Some(done_tx3),
        })
        .await;
    assert_eq!(ack_rx3.await.expect("ack"), Ok(()));
    assert_eq!(td.driver.retire_reason, Some(RetireReason::ApplySettings));
    assert_eq!(td.driver.parked_deliveries.len(), 1);
    assert_eq!(td.driver.retire_waiters.len(), 1);
    assert!(matches!(done_rx3.try_recv(), Err(tokio::sync::oneshot::error::TryRecvError::Empty)));
}

#[tokio::test]
async fn retire_archive_upgrades_in_progress_idle_retire_and_rejects_all_parked_deliveries() {
    let mut td = TestDriver::new().await;
    td.driver.retiring = true;
    td.driver.retire_reason = Some(RetireReason::Idle);
    td.driver.retire_stage = RetireStage::SigtermSent;
    let (p1_tx, p1_rx) = tokio::sync::oneshot::channel();
    let (p2_tx, p2_rx) = tokio::sync::oneshot::channel();
    td.driver.parked_deliveries.push(p1_tx);
    td.driver.parked_deliveries.push(p2_tx);

    let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
    let (done_tx, mut done_rx) = tokio::sync::oneshot::channel();
    td.driver
        .on_command(Cmd::Retire {
            reason: RetireReason::Archive,
            ack: Some(ack_tx),
            done: Some(done_tx),
        })
        .await;

    assert_eq!(ack_rx.await.expect("ack"), Ok(()));
    assert_eq!(td.driver.retire_reason, Some(RetireReason::Archive));
    assert_eq!(td.driver.retire_stage, RetireStage::SigtermSent);
    assert!(td.driver.parked_deliveries.is_empty());
    assert_eq!(
        p1_rx.await.expect("parked 1"),
        LandOutcome::Rejected(EXPECTED_ARCHIVE_DELIVER_ERR.to_string())
    );
    assert_eq!(
        p2_rx.await.expect("parked 2"),
        LandOutcome::Rejected(EXPECTED_ARCHIVE_DELIVER_ERR.to_string())
    );
    assert_eq!(td.driver.retire_waiters.len(), 1);
    assert!(matches!(done_rx.try_recv(), Err(tokio::sync::oneshot::error::TryRecvError::Empty)));
    td.assert_no_peer_lines().await;

    // Also upgrade when ack is None and only done is supplied.
    let mut td2 = TestDriver::new().await;
    td2.driver.retiring = true;
    td2.driver.retire_reason = Some(RetireReason::Idle);
    td2.driver.retire_stage = RetireStage::StdinClosed;
    let (p3_tx, p3_rx) = tokio::sync::oneshot::channel();
    td2.driver.parked_deliveries.push(p3_tx);
    let (done_tx2, mut done_rx2) = tokio::sync::oneshot::channel();
    td2.driver
        .on_command(Cmd::Retire {
            reason: RetireReason::Archive,
            ack: None,
            done: Some(done_tx2),
        })
        .await;
    assert_eq!(td2.driver.retire_reason, Some(RetireReason::Archive));
    assert!(td2.driver.parked_deliveries.is_empty());
    assert_eq!(
        p3_rx.await.expect("parked 3"),
        LandOutcome::Rejected(EXPECTED_ARCHIVE_DELIVER_ERR.to_string())
    );
    assert_eq!(td2.driver.retire_waiters.len(), 1);
    assert!(matches!(done_rx2.try_recv(), Err(tokio::sync::oneshot::error::TryRecvError::Empty)));
}

#[tokio::test]
async fn retire_joining_archive_answers_ack_before_refusing_parked_deliveries() {
    let mut td = TestDriver::new().await;
    td.driver.retiring = true;
    td.driver.retire_reason = Some(RetireReason::Idle);
    td.driver.retire_stage = RetireStage::StdinClosed;
    let (parked_tx, parked_rx) = tokio::sync::oneshot::channel::<LandOutcome>();
    let parked_rx = Arc::new(Mutex::new(parked_rx));
    td.driver.parked_deliveries.push(parked_tx);

    let (ack_tx, mut ack_rx) = tokio::sync::oneshot::channel();
    let untouched = Arc::new(Mutex::new(None));
    let seen = untouched.clone();
    let parked = parked_rx.clone();
    arm_waker(&mut ack_rx, move || {
        let state = parked.lock().expect("parked").try_recv();
        let still_parked = matches!(state, Err(tokio::sync::oneshot::error::TryRecvError::Empty));
        *seen.lock().expect("seen") = Some(still_parked);
    });
    td.driver
        .on_command(Cmd::Retire {
            reason: RetireReason::Archive,
            ack: Some(ack_tx),
            done: None,
        })
        .await;

    assert_eq!(
        *untouched.lock().expect("seen"),
        Some(true),
        "a parked send must still be waiting when `ack` is answered"
    );
    assert_eq!(ack_rx.await.expect("ack"), Ok(()));
    assert_eq!(
        parked_rx.lock().expect("parked").try_recv().expect("refused"),
        LandOutcome::Rejected(EXPECTED_ARCHIVE_DELIVER_ERR.to_string())
    );
}

#[tokio::test]
async fn retire_archive_joins_active_archive_and_upgrades_adopted_archived() {
    for first in [RetireReason::Archive, RetireReason::AdoptedArchived] {
        let mut td = TestDriver::new().await;
        td.driver.retiring = true;
        td.driver.retire_reason = Some(first);
        td.driver.retire_stage = RetireStage::StdinClosed;
        let (earlier, _earlier_rx) = tokio::sync::oneshot::channel();
        td.driver.retire_waiters.push(earlier);

        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        let (done_tx, mut done_rx) = tokio::sync::oneshot::channel();
        td.driver
            .on_command(Cmd::Retire {
                reason: RetireReason::Archive,
                ack: Some(ack_tx),
                done: Some(done_tx),
            })
            .await;

        assert_eq!(ack_rx.await.expect("ack"), Ok(()));
        assert_eq!(td.driver.retire_reason, Some(RetireReason::Archive));
        assert_eq!(td.driver.retire_waiters.len(), 2);
        assert!(matches!(done_rx.try_recv(), Err(tokio::sync::oneshot::error::TryRecvError::Empty)));
        td.assert_no_peer_lines().await;
    }
}

#[tokio::test]
async fn retire_non_archive_while_retiring_does_not_upgrade_downgrade_or_drain_parked() {
    for initial in [RetireReason::Idle, RetireReason::Archive] {
        let mut td = TestDriver::new().await;
        td.driver.retiring = true;
        td.driver.retire_reason = Some(initial);
        td.driver.retire_stage = RetireStage::StdinClosed;
        let (p_tx, mut p_rx) = tokio::sync::oneshot::channel();
        td.driver.parked_deliveries.push(p_tx);

        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        let (done_tx, mut done_rx) = tokio::sync::oneshot::channel();
        td.driver
            .on_command(Cmd::Retire {
                reason: RetireReason::Idle,
                ack: Some(ack_tx),
                done: Some(done_tx),
            })
            .await;

        assert_eq!(ack_rx.await.expect("ack"), Ok(()));
        assert_eq!(td.driver.retire_reason, Some(initial));
        assert_eq!(td.driver.parked_deliveries.len(), 1);
        assert!(matches!(p_rx.try_recv(), Err(tokio::sync::oneshot::error::TryRecvError::Empty)));
        assert_eq!(td.driver.retire_waiters.len(), 1);
        assert!(matches!(done_rx.try_recv(), Err(tokio::sync::oneshot::error::TryRecvError::Empty)));
        td.assert_no_peer_lines().await;
    }
}

// =================================================================== Retire (first Archive)

#[tokio::test]
async fn retire_archive_refuses_each_of_the_nine_busy_conditions_individually() {
    struct BusyCase {
        name: &'static str,
        make_busy: fn(&mut TestDriver),
    }
    let cases = [
        BusyCase {
            name: "turn",
            make_busy: |td| td.install_active_turn(1),
        },
        BusyCase {
            name: "not_ready",
            make_busy: |td| td.driver.ready = false,
        },
        BusyCase {
            name: "replaying",
            make_busy: |td| td.driver.replaying = true,
        },
        BusyCase {
            name: "queue",
            make_busy: |td| {
                let msg = td.pending("queued");
                td.driver.queue.push_back(msg);
            },
        },
        BusyCase {
            name: "delivered_ahead",
            make_busy: |td| {
                let msg = td.pending("steered");
                td.driver.delivered_ahead.push_back(msg);
            },
        },
        BusyCase {
            name: "hold",
            make_busy: |td| td.driver.set_hold(Some(sample_hold("acct-a"))),
        },
        BusyCase {
            name: "awaiting_user_question",
            make_busy: |td| td.driver.asked.push(sample_question("q-1")),
        },
        BusyCase {
            name: "awaiting_user_permission",
            make_busy: |td| {
                td.driver.pending_permissions.push(sample_permission("p-1"));
            },
        },
        BusyCase {
            name: "background",
            make_busy: |td| {
                td.driver.background.observe(TaskSeen {
                    id: "bg-1".to_string(),
                    tool_use_id: None,
                    description: Some("running".to_string()),
                    task_type: None,
                });
            },
        },
        BusyCase {
            name: "awaiting_background",
            make_busy: |td| td.driver.awaiting_background = true,
        },
    ];

    for BusyCase { name, make_busy } in cases {
        // 1. Both ack and done: only ack gets Busy(ARCHIVE_BUSY_ERR), done is dropped.
        let probes = Arc::new(AtomicUsize::new(0));
        let probes_cb = probes.clone();
        let cache = ProcessTableCache::with_lister(Arc::new(move || {
            probes_cb.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Some(Vec::new()) })
        }));
        let mut td = TestDriver::with_process_cache(cache).await;
        observe_active_cron(&mut td.driver.scheduled, "tu-b", "cron-b", "every 5 min");
        make_busy(&mut td);

        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        td.driver
            .on_command(Cmd::Retire {
                reason: RetireReason::Archive,
                ack: Some(ack_tx),
                done: Some(done_tx),
            })
            .await;

        assert_eq!(
            ack_rx.await.expect("ack"),
            Err(ArchiveRefusal::Busy(ARCHIVE_BUSY_ERR.to_string())),
            "busy condition `{name}` must refuse via ack"
        );
        assert!(done_rx.await.is_err(), "busy condition `{name}` must not answer done when ack is set");
        assert!(!td.driver.retiring, "busy condition `{name}` must not start retiring");
        assert!(td.driver.retire_waiters.is_empty());
        assert_eq!(td.driver.scheduled.active_count(Instant::now()), 1, "must not clear scheduled");
        assert_eq!(probes.load(Ordering::SeqCst), 0, "busy condition `{name}` must not probe ps");
        td.assert_no_peer_lines().await;

        // 2. ack: None, done: Some -> done gets Busy(ARCHIVE_BUSY_ERR).
        let (done_tx2, done_rx2) = tokio::sync::oneshot::channel();
        td.driver
            .on_command(Cmd::Retire {
                reason: RetireReason::Archive,
                ack: None,
                done: Some(done_tx2),
            })
            .await;
        assert_eq!(
            done_rx2.await.expect("done"),
            Err(ArchiveRefusal::Busy(ARCHIVE_BUSY_ERR.to_string())),
            "busy condition `{name}` must refuse via done when ack is None"
        );
        assert!(!td.driver.retiring);
        assert!(td.driver.retire_waiters.is_empty());
    }
}

#[tokio::test]
async fn retire_archive_prunes_expired_scheduled_tasks_before_busy_check_and_cleanup_report() {
    // 1. Even when refused as busy, expired scheduled tasks are pruned first.
    let mut td_busy = TestDriver::new().await;
    seed_expired_wakeup(&mut td_busy.driver.scheduled).await;
    td_busy.install_active_turn(1);

    let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
    td_busy
        .driver
        .on_command(Cmd::Retire {
            reason: RetireReason::Archive,
            ack: Some(ack_tx),
            done: None,
        })
        .await;
    assert_eq!(ack_rx.await.expect("ack"), Err(ArchiveRefusal::Busy(ARCHIVE_BUSY_ERR.to_string())));
    assert!(
        format!("{:?}", td_busy.driver.scheduled).contains("wakeup_until: None"),
        "expired wakeup must be pruned before busy refusal, got {:?}",
        td_busy.driver.scheduled
    );

    // 2. Idle with only an expired wakeup: pruned, not listed in cancelled_scheduled_tasks.
    let mut td_idle = TestDriver::new().await;
    seed_expired_wakeup(&mut td_idle.driver.scheduled).await;

    let (ack_tx2, ack_rx2) = tokio::sync::oneshot::channel();
    td_idle
        .driver
        .on_command(Cmd::Retire {
            reason: RetireReason::Archive,
            ack: Some(ack_tx2),
            done: None,
        })
        .await;
    assert_eq!(ack_rx2.await.expect("ack"), Ok(()));
    assert!(td_idle.driver.retiring);
    assert_eq!(td_idle.driver.retire_cleanup, ArchiveCleanup::default());
    assert!(
        format!("{:?}", td_idle.driver.scheduled).contains("wakeup_until: None"),
        "expired wakeup must be pruned on idle archive, got {:?}",
        td_idle.driver.scheduled
    );
}

#[tokio::test]
async fn retire_archive_proceeds_when_process_table_read_fails() {
    let cache = ProcessTableCache::with_lister(Arc::new(|| Box::pin(async { None })));
    let mut td = TestDriver::with_process_cache(cache).await;

    let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
    let (done_tx, mut done_rx) = tokio::sync::oneshot::channel();
    td.driver
        .on_command(Cmd::Retire {
            reason: RetireReason::Archive,
            ack: Some(ack_tx),
            done: Some(done_tx),
        })
        .await;

    assert_eq!(ack_rx.await.expect("ack"), Ok(()));
    assert!(td.driver.retiring);
    assert_eq!(td.driver.retire_reason, Some(RetireReason::Archive));
    assert_eq!(td.driver.retire_stage, RetireStage::StdinClosed);
    assert!(td.driver.retire_deadline.is_some());
    assert_eq!(td.driver.retire_claude_pid, FAKE_PID);
    assert!(td.driver.retire_child_targets.is_empty());
    assert_eq!(td.driver.retire_cleanup, ArchiveCleanup::default());
    assert_eq!(td.driver.retire_waiters.len(), 1);
    assert!(matches!(done_rx.try_recv(), Err(tokio::sync::oneshot::error::TryRecvError::Empty)));
    assert_eq!(td.recv_peer_line().await, droppen_provider::shim::CLOSE_STDIN);
}

#[tokio::test]
async fn retire_archive_ack_closed_during_process_probe_aborts_with_zero_side_effects() {
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let entered_slot = Arc::new(Mutex::new(Some(entered_tx)));
    let release_slot = Arc::new(Mutex::new(Some(release_rx)));
    let cache = ProcessTableCache::with_lister(Arc::new(move || {
        let entered = entered_slot.lock().expect("entered").take();
        let release = release_slot.lock().expect("release").take();
        Box::pin(async move {
            if let Some(tx) = entered {
                let _ = tx.send(());
            }
            if let Some(rx) = release {
                let _ = rx.await;
            }
            Some(vec![ProcessInfo {
                pid: 55_001,
                ppid: FAKE_PID,
                pgid: FAKE_PID,
                command: "/bin/sleep 60".to_string(),
            }])
        })
    }));
    let mut td = TestDriver::with_process_cache(cache).await;
    observe_active_cron(&mut td.driver.scheduled, "tu-keep", "cron-keep", "every 5 min");
    let dropped_before = td.registry.retire_dropped_closed();

    let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
    let (done_tx, done_rx) = tokio::sync::oneshot::channel();

    {
        let cmd_fut = td.driver.on_command(Cmd::Retire {
            reason: RetireReason::Archive,
            ack: Some(ack_tx),
            done: Some(done_tx),
        });
        tokio::pin!(cmd_fut);

        let mut ack_rx = Some(ack_rx);
        let mut entered_rx = Some(entered_rx);
        let mut release_tx = Some(release_tx);
        loop {
            tokio::select! {
                biased;
                () = &mut cmd_fut => break,
                Ok(()) = async {
                    match entered_rx.as_mut() {
                        Some(rx) => rx.await,
                        None => std::future::pending().await,
                    }
                } => {
                    entered_rx = None;
                    // Caller disconnects while `non_mcp_children().await` is in flight.
                    drop(ack_rx.take());
                    if let Some(tx) = release_tx.take() {
                        let _ = tx.send(());
                    }
                }
            }
        }
    }

    assert_eq!(td.registry.retire_dropped_closed(), dropped_before + 1);
    assert!(!td.driver.retiring);
    assert_eq!(td.driver.retire_reason, None);
    assert_eq!(td.driver.retire_stage, RetireStage::None);
    assert_eq!(td.driver.retire_deadline, None);
    assert_eq!(td.driver.retire_claude_pid, 0);
    assert!(td.driver.retire_child_targets.is_empty());
    assert_eq!(td.driver.retire_cleanup, ArchiveCleanup::default());
    assert!(td.driver.retire_waiters.is_empty());
    assert!(done_rx.await.is_err(), "done must be dropped unanswered");
    assert_eq!(
        td.driver.scheduled.active_descriptions(Instant::now()),
        vec!["cron-keep (every 5 min)".to_string()],
        "scheduled tasks must remain intact when ack closed during probe"
    );
    td.assert_no_peer_lines().await;
}

#[tokio::test]
async fn retire_archive_cleanup_matrix_for_scheduled_tasks_and_non_mcp_children() {
    let non_mcp_proc = ProcessInfo {
        pid: 60_001,
        ppid: FAKE_PID,
        pgid: FAKE_PID,
        command: "/usr/bin/python3 worker.py".to_string(),
    };
    let expected_child = ChildProcess {
        pid: 60_001,
        ppid: FAKE_PID,
        pgid: FAKE_PID,
        start_token: Some("tok-60001".to_string()),
        command: "/usr/bin/python3 worker.py".to_string(),
    };

    for (with_scheduled, with_children, with_ack) in [(false, false, true), (true, false, true), (false, true, true), (true, true, false)] {
        let procs = if with_children { vec![non_mcp_proc.clone()] } else { Vec::new() };
        let cache = ProcessTableCache::with_lister_and_tokens(
            Arc::new(move || {
                let list = procs.clone();
                Box::pin(async move { Some(list) })
            }),
            Arc::new(|pid| Some(format!("tok-{pid}"))),
        );
        let mut td = TestDriver::with_process_cache(cache).await;
        if with_scheduled {
            observe_active_cron(&mut td.driver.scheduled, "tu-m1", "cron-a", "every 5 min");
            observe_active_wakeup(&mut td.driver.scheduled, "tu-m2");
        }

        let (ack, ack_rx) = if with_ack {
            let (tx, rx) = tokio::sync::oneshot::channel();
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        let (done_tx, mut done_rx) = tokio::sync::oneshot::channel();

        td.driver
            .on_command(Cmd::Retire {
                reason: RetireReason::Archive,
                ack,
                done: Some(done_tx),
            })
            .await;

        if let Some(rx) = ack_rx {
            assert_eq!(rx.await.expect("ack"), Ok(()));
        }
        assert!(td.driver.retiring);
        assert_eq!(td.driver.retire_reason, Some(RetireReason::Archive));
        assert_eq!(td.driver.retire_stage, RetireStage::StdinClosed);
        assert_eq!(td.driver.retire_claude_pid, FAKE_PID);
        assert_eq!(td.driver.retire_waiters.len(), 1);
        assert!(matches!(done_rx.try_recv(), Err(tokio::sync::oneshot::error::TryRecvError::Empty)));

        let expected_cancelled = if with_scheduled {
            vec!["cron-a (every 5 min)".to_string(), "scheduled wakeup".to_string()]
        } else {
            Vec::new()
        };
        assert_eq!(
            td.driver.retire_cleanup,
            ArchiveCleanup {
                cancelled_scheduled_tasks: expected_cancelled,
                terminated_children: Vec::new(),
                surviving_children: Vec::new(),
                force_killed: None,
            }
        );
        assert_eq!(td.driver.scheduled.active_count(Instant::now()), 0);
        if with_children {
            assert_eq!(td.driver.retire_child_targets, vec![expected_child.clone()]);
        } else {
            assert!(td.driver.retire_child_targets.is_empty());
        }
        assert_eq!(td.recv_peer_line().await, droppen_provider::shim::CLOSE_STDIN);
    }
}

#[tokio::test]
async fn retire_archive_reports_wakeup_that_expires_during_process_probe() {
    let until = Arc::new(Mutex::new(None::<Instant>));
    let deadline = until.clone();
    let cache = ProcessTableCache::with_lister(Arc::new(move || {
        let deadline = deadline.lock().expect("deadline").expect("seeded first");
        Box::pin(async move {
            while Instant::now() <= deadline {
                tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await;
            }
            Some(Vec::new())
        })
    }));
    let mut td = TestDriver::with_process_cache(cache).await;
    // `ScheduleWakeup` of 60 s plus 30 s of slack, asked for 89.5 s ago.
    let asked = chrono::DateTime::<chrono::Utc>::from(SystemTime::now() - Duration::from_millis(89_500)).to_rfc3339();
    td.driver.scheduled.observe(&serde_json::json!({
        "type": "assistant",
        "message": {
            "role": "assistant",
            "content": [{
                "type": "tool_use",
                "id": "tu",
                "name": "ScheduleWakeup",
                "input": { "delaySeconds": 60 }
            }]
        }
    }));
    td.driver.scheduled.observe(&serde_json::json!({
        "type": "user",
        "timestamp": asked,
        "message": {
            "role": "user",
            "content": [{
                "type": "tool_result",
                "tool_use_id": "tu",
                "content": "scheduled"
            }]
        }
    }));
    *until.lock().expect("deadline") = Some(td.driver.scheduled.next_expiry(Instant::now()).expect("still active"));

    let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
    td.driver
        .on_command(Cmd::Retire {
            reason: RetireReason::Archive,
            ack: Some(ack_tx),
            done: None,
        })
        .await;
    assert_eq!(ack_rx.await.expect("ack"), Ok(()));
    assert_eq!(td.driver.retire_cleanup.cancelled_scheduled_tasks, vec!["scheduled wakeup".to_string()]);
}

#[tokio::test]
async fn retire_archive_logs_cleanup_without_raw_child_command_line() {
    let cache = ProcessTableCache::with_lister_and_tokens(
        Arc::new(|| {
            Box::pin(async {
                Some(vec![ProcessInfo {
                    pid: 60_001,
                    ppid: FAKE_PID,
                    pgid: FAKE_PID,
                    command: "/usr/bin/python3 --token=hunter2".to_string(),
                }])
            })
        }),
        Arc::new(|pid| Some(format!("tok-{pid}"))),
    );
    let mut td = TestDriver::with_process_cache(cache).await;
    observe_active_cron(&mut td.driver.scheduled, "tu", "cron-a", "every 5 min");
    let logs = Capture::start();
    let (ack_tx, mut ack_rx) = tokio::sync::oneshot::channel();
    let at_ack = Arc::new(Mutex::new(String::new()));
    let seen = at_ack.clone();
    let captured = logs.logs.clone();
    arm_waker(&mut ack_rx, move || *seen.lock().expect("seen") = captured.text());
    td.driver
        .on_command(Cmd::Retire {
            reason: RetireReason::Archive,
            ack: Some(ack_tx),
            done: None,
        })
        .await;

    let text = logs.logs.text();
    let label = td.driver.retire_child_targets[0].safe_label();
    for line in [
        "INFO droppen_provider_claude_code::resident::queue: cancelling session-only scheduled tasks on archive",
        "INFO droppen_provider_claude_code::resident::queue: archiving Claude session with running non-MCP child processes",
        "tasks=cron-a (every 5 min)",
        &format!("children={label}"),
    ] {
        assert!(text.contains(line), "no `{line}` in {text}");
    }
    assert!(!text.contains("hunter2"), "a raw command line was logged: {text}");
    assert!(
        !at_ack.lock().expect("seen").contains("cancelling"),
        "`ack` is answered before anything is cancelled"
    );
}

#[tokio::test]
async fn retire_archive_warns_when_process_table_read_fails() {
    let mut td = TestDriver::with_process_cache(ProcessTableCache::with_lister(Arc::new(|| Box::pin(async { None })))).await;
    let logs = Capture::start();
    td.driver
        .on_command(Cmd::Retire {
            reason: RetireReason::Archive,
            ack: None,
            done: None,
        })
        .await;
    let text = logs.logs.text();
    assert!(
        text.contains(
            "WARN droppen_provider_claude_code::resident::queue: could not read process table while archiving Claude session; proceeding with graceful retirement"
        ),
        "{text}"
    );
    assert!(td.driver.retiring);
}

// =================================================================== Retire (first non-Archive)

#[tokio::test]
async fn retire_first_non_archive_handles_open_ack_none_ack_and_closed_ack() {
    // 1. Open ack + done, even while busy and with scheduled work: retires without busy check or ps probe.
    let probes = Arc::new(AtomicUsize::new(0));
    let probes_cb = probes.clone();
    let cache = ProcessTableCache::with_lister(Arc::new(move || {
        probes_cb.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Some(Vec::new()) })
    }));
    let mut td = TestDriver::with_process_cache(cache).await;
    td.install_active_turn(10);
    observe_active_cron(&mut td.driver.scheduled, "tu-na", "cron-na", "every 5 min");

    let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
    let (done_tx, mut done_rx) = tokio::sync::oneshot::channel();
    td.driver
        .on_command(Cmd::Retire {
            reason: RetireReason::Idle,
            ack: Some(ack_tx),
            done: Some(done_tx),
        })
        .await;

    assert_eq!(ack_rx.await.expect("ack"), Ok(()));
    assert!(td.driver.retiring);
    assert_eq!(td.driver.retire_reason, Some(RetireReason::Idle));
    assert_eq!(td.driver.retire_stage, RetireStage::StdinClosed);
    assert_eq!(td.driver.retire_claude_pid, 0);
    assert!(td.driver.retire_child_targets.is_empty());
    assert_eq!(td.driver.retire_cleanup, ArchiveCleanup::default());
    assert_eq!(
        td.driver.scheduled.active_count(Instant::now()),
        1,
        "non-Archive must not clear scheduled"
    );
    assert_eq!(probes.load(Ordering::SeqCst), 0, "non-Archive must not probe process table");
    assert_eq!(td.driver.retire_waiters.len(), 1);
    assert!(matches!(done_rx.try_recv(), Err(tokio::sync::oneshot::error::TryRecvError::Empty)));
    assert_eq!(td.recv_peer_line().await, droppen_provider::shim::CLOSE_STDIN);

    // 2. ack: None, done: Some -> starts retirement and registers waiter.
    let mut td_none = TestDriver::new().await;
    let (done_tx2, mut done_rx2) = tokio::sync::oneshot::channel();
    td_none
        .driver
        .on_command(Cmd::Retire {
            reason: RetireReason::ApplySettings,
            ack: None,
            done: Some(done_tx2),
        })
        .await;
    assert!(td_none.driver.retiring);
    assert_eq!(td_none.driver.retire_reason, Some(RetireReason::ApplySettings));
    assert_eq!(td_none.driver.retire_stage, RetireStage::StdinClosed);
    assert_eq!(td_none.driver.retire_waiters.len(), 1);
    assert!(matches!(done_rx2.try_recv(), Err(tokio::sync::oneshot::error::TryRecvError::Empty)));
    assert_eq!(td_none.recv_peer_line().await, droppen_provider::shim::CLOSE_STDIN);

    // 3. Closed ack + done: notes drop, does not start retirement or register waiter.
    let mut td_closed = TestDriver::new().await;
    let (ack_tx3, ack_rx3) = tokio::sync::oneshot::channel();
    drop(ack_rx3);
    let (done_tx3, done_rx3) = tokio::sync::oneshot::channel();
    let dropped_before = td_closed.registry.retire_dropped_closed();
    td_closed
        .driver
        .on_command(Cmd::Retire {
            reason: RetireReason::Idle,
            ack: Some(ack_tx3),
            done: Some(done_tx3),
        })
        .await;
    assert_eq!(td_closed.registry.retire_dropped_closed(), dropped_before + 1);
    assert!(!td_closed.driver.retiring);
    assert_eq!(td_closed.driver.retire_reason, None);
    assert!(td_closed.driver.retire_waiters.is_empty());
    assert!(done_rx3.await.is_err());
    td_closed.assert_no_peer_lines().await;
}

#[tokio::test]
async fn retire_first_non_archive_answers_ack_before_starting_retirement() {
    let mut td = TestDriver::new().await;
    let logs = Capture::start();
    let (ack_tx, mut ack_rx) = tokio::sync::oneshot::channel();
    let at_ack = Arc::new(Mutex::new(None));
    let seen = at_ack.clone();
    let captured = logs.logs.clone();
    arm_waker(&mut ack_rx, move || *seen.lock().expect("seen") = Some(captured.text()));
    td.driver
        .on_command(Cmd::Retire {
            reason: RetireReason::Idle,
            ack: Some(ack_tx),
            done: None,
        })
        .await;

    const STARTED: &str = "starting graceful retirement of resident claude";
    let before_start = at_ack.lock().expect("seen").clone().expect("ack answered");
    assert!(!before_start.contains(STARTED));
    assert!(logs.logs.text().contains(STARTED));
}

// =================================================================== Short command arms

#[tokio::test]
async fn short_command_arms_dispatch_and_reply() {
    let mut td = TestDriver::new().await;

    let (drop_tx, drop_rx) = tokio::sync::oneshot::channel();
    td.driver
        .on_command(Cmd::Drop {
            qid: "missing".to_string(),
            reply: drop_tx,
        })
        .await;
    assert_eq!(drop_rx.await.expect("drop"), QueueOutcome::Unknown);

    let (steer_tx, steer_rx) = tokio::sync::oneshot::channel();
    td.driver
        .on_command(Cmd::Steer {
            qid: "missing".to_string(),
            reply: steer_tx,
        })
        .await;
    assert_eq!(steer_rx.await.expect("steer"), QueueOutcome::Unknown);

    let (ans_tx, ans_rx) = tokio::sync::oneshot::channel();
    td.driver
        .on_command(Cmd::Answer {
            request_id: "missing".to_string(),
            reply: Reply::Dismiss,
            by: None,
            respond: ans_tx,
        })
        .await;
    assert!(matches!(ans_rx.await.expect("answer"), AnswerOutcome::Unknown));

    let (perm_tx, perm_rx) = tokio::sync::oneshot::channel();
    td.driver
        .on_command(Cmd::RespondPermission {
            request_id: "missing".to_string(),
            reply: PermissionReply::Cancel,
            by: None,
            respond: perm_tx,
        })
        .await;
    assert!(matches!(perm_rx.await.expect("perm"), PermissionOutcome::Unknown));
}
