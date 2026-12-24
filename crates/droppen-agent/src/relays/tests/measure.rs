#![cfg(test)]

use std::sync::atomic::AtomicU64;

use super::*;

struct FakeClock {
    wall: AtomicU64,
    mono: AtomicU64,
}

impl FakeClock {
    fn new(wall_ms: u64) -> Arc<Self> {
        Arc::new(Self {
            wall: AtomicU64::new(wall_ms),
            mono: AtomicU64::new(1_000),
        })
    }

    fn advance_wall(&self, delta: Duration) {
        self.wall.fetch_add(delta.as_millis() as u64, Ordering::SeqCst);
    }

    fn set_wall(&self, wall_ms: u64) {
        self.wall.store(wall_ms, Ordering::SeqCst);
    }
}

impl droppen_proto::clock_skew::DualClock for FakeClock {
    fn wall_ms(&self) -> u64 {
        self.wall.load(Ordering::SeqCst)
    }

    fn mono_ms(&self) -> u64 {
        self.mono.load(Ordering::SeqCst)
    }
}

fn test_shared_with_clock(name: &str, wall_ms: u64) -> (tempfile::TempDir, Arc<Shared>, Arc<FakeClock>) {
    let dir = tempfile::tempdir().unwrap();
    let paths = droppen_instance::paths::Paths::for_instance(dir.path().to_path_buf(), name);
    let st = crate::state::AgentState::enrolling("http://hub.invalid", "a-1", "m-1", [0; 16], wall_ms);
    let mut shared = crate::link::test_shared(
        &paths,
        st,
        droppen_proto::identity::MachineIdentity::from_seed(&[5; 32]),
        crate::streams::Handle::detached(),
        crate::rotation::no_restart(),
    );
    let clock = FakeClock::new(wall_ms);
    Arc::get_mut(&mut shared).unwrap().dual_clock = clock.clone();
    (dir, shared, clock)
}

fn probe(id: &str, origin: &str, rtt_ms: Option<u32>) -> Probe {
    Probe {
        id: id.into(),
        origin: origin.into(),
        rtt_ms,
    }
}

async fn toggle_ping(fail: Arc<AtomicBool>) -> (SocketAddr, Arc<AtomicUsize>) {
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let addr = serve(axum::Router::new().route(
        "/v1/ping",
        get(move || {
            let fail = fail.clone();
            let counter = counter.clone();
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                if fail.load(Ordering::SeqCst) {
                    (axum::http::StatusCode::SERVICE_UNAVAILABLE, "down")
                } else {
                    (axum::http::StatusCode::OK, "ok")
                }
            }
        }),
    ))
    .await;
    (addr, hits)
}

struct GatedPing {
    addr: SocketAddr,
    hits: Arc<AtomicUsize>,
    started: Arc<tokio::sync::Notify>,
    release: Arc<AtomicBool>,
    release_notify: Arc<tokio::sync::Notify>,
}

impl GatedPing {
    async fn start() -> Self {
        let hits = Arc::new(AtomicUsize::new(0));
        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(AtomicBool::new(false));
        let release_notify = Arc::new(tokio::sync::Notify::new());
        let addr = serve(axum::Router::new().route(
            "/v1/ping",
            get({
                let hits = hits.clone();
                let started = started.clone();
                let release = release.clone();
                let release_notify = release_notify.clone();
                move || {
                    let hits = hits.clone();
                    let started = started.clone();
                    let release = release.clone();
                    let release_notify = release_notify.clone();
                    async move {
                        if hits.fetch_add(1, Ordering::SeqCst) == 0 {
                            started.notify_waiters();
                            while !release.load(Ordering::SeqCst) {
                                release_notify.notified().await;
                            }
                        }
                        "ok"
                    }
                }
            }),
        ))
        .await;
        Self {
            addr,
            hits,
            started,
            release,
            release_notify,
        }
    }

    async fn wait_first_hit(&self) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while self.hits.load(Ordering::SeqCst) == 0 {
                self.started.notified().await;
            }
        })
        .await
        .expect("timed out waiting for first gated ping");
    }

    fn release(&self) {
        self.release.store(true, Ordering::SeqCst);
        self.release_notify.notify_waiters();
    }
}

struct TestManager {
    handle: Handle,
    hub_rx: mpsc::UnboundedReceiver<String>,
    measured_count: Arc<AtomicUsize>,
    measured_notify: Arc<tokio::sync::Notify>,
}

impl TestManager {
    fn spawn(shared: Arc<Shared>) -> Self {
        let (to_mgr_tx, to_mgr_rx) = mpsc::unbounded_channel();
        let (from_tasks_tx, mut from_tasks_rx) = mpsc::unbounded_channel();
        let (hub_tx, hub_rx) = mpsc::unbounded_channel();
        let measured_count = Arc::new(AtomicUsize::new(0));
        let measured_notify = Arc::new(tokio::sync::Notify::new());
        let forward_tx = to_mgr_tx.clone();
        let count = measured_count.clone();
        let notify = measured_notify.clone();
        tokio::spawn(async move {
            while let Some(ev) = from_tasks_rx.recv().await {
                let is_measured = matches!(ev, Event::Measured { .. });
                let _ = forward_tx.send(ev);
                if is_measured {
                    count.fetch_add(1, Ordering::SeqCst);
                    notify.notify_waiters();
                }
            }
        });
        let handle = Handle { tx: to_mgr_tx };
        tokio::spawn(manage_with(shared, to_mgr_rx, from_tasks_tx, true));
        handle.send(Event::HubUp(hub_tx));
        Self {
            handle,
            hub_rx,
            measured_count,
            measured_notify,
        }
    }

    async fn wait_measured(&self, expected: usize) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while self.measured_count.load(Ordering::SeqCst) < expected {
                self.measured_notify.notified().await;
            }
        })
        .await
        .expect("timed out waiting for Event::Measured");
        // Let manage_with run its synchronous on_measured handler after the forwarder enqueued it.
        for _ in 0..4 {
            tokio::task::yield_now().await;
        }
    }

    async fn recv_relay_state(&mut self) -> Value {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let text = self.hub_rx.recv().await.expect("hub channel closed");
                let v: Value = serde_json::from_str(&text).unwrap();
                if v["t"] == "relay_state" {
                    return v;
                }
            }
        })
        .await
        .expect("timed out waiting for relay_state")
    }

    fn drain_relay_states(&mut self) -> Vec<Value> {
        let mut out = Vec::new();
        while let Ok(text) = self.hub_rx.try_recv() {
            let v: Value = serde_json::from_str(&text).unwrap();
            if v["t"] == "relay_state" {
                out.push(v);
            }
        }
        out
    }

    async fn recv_relay_state_until(&mut self, mut predicate: impl FnMut(&Value) -> bool) -> Vec<Value> {
        let mut seen = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let text = self.hub_rx.recv().await.expect("hub channel closed");
                let v: Value = serde_json::from_str(&text).unwrap();
                if v["t"] == "relay_state" {
                    let matched = predicate(&v);
                    seen.push(v);
                    if matched {
                        return;
                    }
                }
            }
        })
        .await
        .expect("timed out waiting for matching relay_state");
        seen
    }

    fn reconnect(&mut self) {
        let (hub_tx, hub_rx) = mpsc::unbounded_channel();
        self.hub_rx = hub_rx;
        self.handle.send(Event::HubUp(hub_tx));
    }
}

fn relay_set_directory(entries: &[(&str, &str)]) -> Value {
    json!({
        "t": "relay_set",
        "relays": [],
        "emergency": [],
        "directory": entries
            .iter()
            .map(|(id, origin)| json!({"id": id, "origin": origin}))
            .collect::<Vec<_>>(),
    })
}

// --- Pure rule tests (fixed RTTs, no network I/O) ---

#[test]
fn median_after_first_matches_web_rules() {
    assert_eq!(median_after_first(&[]), None);
    assert_eq!(median_after_first(&[12.0]), None);
    // 4 samples -> drop first -> 3 samples -> middle value.
    assert_eq!(median_after_first(&[100.0, 30.0, 10.0, 20.0]), Some(20));
    // 3 samples (1 failure) -> drop first successful -> 2 samples -> mean of the two.
    assert_eq!(median_after_first(&[100.0, 10.0, 20.0]), Some(15));
    // Sub-millisecond loopback rounds up to at least 1 ms.
    assert_eq!(median_after_first(&[0.4, 0.1, 0.2]), Some(1));
}

#[tokio::test(start_paused = true)]
async fn miss_window_preserves_rtt_across_directory_changes_and_drops_at_60s() {
    let (_dir, shared, _clock) = test_shared_with_clock("miss-window", 1_000_000);
    let (hub_tx, mut hub_rx) = mpsc::unbounded_channel();
    let mut m = new_test_manager(shared, mpsc::unbounded_channel().0, Some(hub_tx));
    m.insecure = true;
    m.http = http_client(true);
    m.directory = BTreeMap::from([("r-1".into(), "ws://127.0.0.1:1".into()), ("r-2".into(), "ws://127.0.0.1:2".into())]);

    // Round 1: fixed RTTs -> reported once.
    m.on_measured(
        vec![probe("r-1", "ws://127.0.0.1:1", Some(10)), probe("r-2", "ws://127.0.0.1:2", Some(20))],
        MeasureKind::Round,
        Duration::from_millis(5),
    );
    let initial: Value = serde_json::from_str(&hub_rx.try_recv().expect("initial state")).unwrap();
    assert_eq!(initial["rtts"], json!({"r-1": 10, "r-2": 20}));

    // Round 2 at t = 0: r-2 misses -> preserved, no report, retry deadline is t0 + 60 s.
    let first_miss_at = tokio::time::Instant::now();
    m.on_measured(
        vec![probe("r-1", "ws://127.0.0.1:1", Some(10)), probe("r-2", "ws://127.0.0.1:2", None)],
        MeasureKind::Round,
        Duration::from_millis(5),
    );
    assert_eq!(m.rtts.get("r-2"), Some(&20), "previous RTT preserved on first miss");
    assert_eq!(m.retry_at(), Some(first_miss_at + RETRY_AFTER));
    assert!(hub_rx.try_recv().is_err(), "fixed RTTs with preserved r-2 must not report");

    // Directory churn at t = 30 s (r-3 added) and another miss on r-2 must NOT reset first_miss_at.
    tokio::time::advance(Duration::from_secs(30)).await;
    m.directory.insert("r-3".into(), "ws://127.0.0.1:3".into());
    m.on_measured(
        vec![
            probe("r-1", "ws://127.0.0.1:1", Some(10)),
            probe("r-2", "ws://127.0.0.1:2", None),
            probe("r-3", "ws://127.0.0.1:3", Some(30)),
        ],
        MeasureKind::Round,
        Duration::from_millis(5),
    );
    assert_eq!(m.rtts.get("r-2"), Some(&20), "still under 60 s window");
    assert_eq!(
        m.retry_at(),
        Some(first_miss_at + RETRY_AFTER),
        "miss timestamp must not reset on new round"
    );
    let with_r3: Value = serde_json::from_str(&hub_rx.try_recv().expect("r-3 added")).unwrap();
    assert_eq!(with_r3["rtts"], json!({"r-1": 10, "r-2": 20, "r-3": 30}));

    // At t = 60 s from first miss: missing again drops r-2, clears its miss entry, and reports.
    tokio::time::advance(Duration::from_secs(30)).await;
    m.on_measured(vec![probe("r-2", "ws://127.0.0.1:2", None)], MeasureKind::Retry, Duration::from_millis(5));
    assert!(!m.rtts.contains_key("r-2"), "r-2 dropped once missed for >= 60 s");
    assert_eq!(m.retry_at(), None, "no further retry after drop");
    let dropped: Value = serde_json::from_str(&hub_rx.try_recv().expect("drop reported")).unwrap();
    assert_eq!(dropped["rtts"], json!({"r-1": 10, "r-3": 30}));
}

#[tokio::test(start_paused = true)]
async fn recovery_clears_miss_timestamp_so_later_miss_gets_full_window() {
    let (_dir, shared, _clock) = test_shared_with_clock("miss-recover", 1_000_000);
    let (hub_tx, mut hub_rx) = mpsc::unbounded_channel();
    let mut m = new_test_manager(shared, mpsc::unbounded_channel().0, Some(hub_tx));
    m.insecure = true;
    m.http = http_client(true);
    m.directory = BTreeMap::from([("r-1".into(), "ws://127.0.0.1:1".into())]);

    m.on_measured(
        vec![probe("r-1", "ws://127.0.0.1:1", Some(20))],
        MeasureKind::Round,
        Duration::from_millis(1),
    );
    let _ = hub_rx.try_recv().expect("initial state");

    m.on_measured(vec![probe("r-1", "ws://127.0.0.1:1", None)], MeasureKind::Round, Duration::from_millis(1));
    assert!(m.retry_at().is_some());

    // Recover at t = 30 s with unchanged RTT: miss timestamp cleared, no report.
    tokio::time::advance(Duration::from_secs(30)).await;
    m.on_measured(
        vec![probe("r-1", "ws://127.0.0.1:1", Some(20))],
        MeasureKind::Round,
        Duration::from_millis(1),
    );
    assert_eq!(m.retry_at(), None);
    assert!(hub_rx.try_recv().is_err());

    // A later miss at t = 100 s starts a fresh 60 s window instead of immediately dropping.
    tokio::time::advance(Duration::from_secs(70)).await;
    let second_miss_at = tokio::time::Instant::now();
    m.on_measured(vec![probe("r-1", "ws://127.0.0.1:1", None)], MeasureKind::Round, Duration::from_millis(1));
    assert_eq!(m.rtts.get("r-1"), Some(&20));
    assert_eq!(m.retry_at(), Some(second_miss_at + RETRY_AFTER));
}

#[tokio::test(start_paused = true)]
async fn disconnected_misses_ignore_failures_and_keep_rtts() {
    let (_dir, shared, _clock) = test_shared_with_clock("disconnected-misses", 1_000_000);
    let (hub_tx, mut hub_rx) = mpsc::unbounded_channel();
    let mut m = new_test_manager(shared, mpsc::unbounded_channel().0, Some(hub_tx));
    m.insecure = true;
    m.http = http_client(true);
    m.directory = BTreeMap::from([("r-1".into(), "ws://127.0.0.1:1".into()), ("r-2".into(), "ws://127.0.0.1:2".into())]);

    m.on_measured(
        vec![probe("r-1", "ws://127.0.0.1:1", Some(10)), probe("r-2", "ws://127.0.0.1:2", Some(20))],
        MeasureKind::Round,
        Duration::from_millis(2),
    );
    let _ = hub_rx.try_recv().expect("initial state");

    m.on_event(Event::HubDown);
    for _ in 0..2 {
        tokio::time::advance(MEASURE_EVERY).await;
        m.on_measured(
            vec![probe("r-1", "ws://127.0.0.1:1", None), probe("r-2", "ws://127.0.0.1:2", None)],
            MeasureKind::Round,
            Duration::from_millis(2),
        );
    }
    assert_eq!(m.rtts, BTreeMap::from([("r-1".into(), 10), ("r-2".into(), 20)]));
    assert!(m.missed_since.is_empty(), "offline misses must not record miss timestamps");
    assert_eq!(m.retry_at(), None);
}

#[tokio::test(start_paused = true)]
async fn hub_up_clears_pre_disconnect_miss_window_for_fresh_60s_grace() {
    let (_dir, shared, clock) = test_shared_with_clock("hub-up-reset-miss", 1_000_000);
    let (hub_tx, mut hub_rx) = mpsc::unbounded_channel();
    let mut m = new_test_manager(shared, mpsc::unbounded_channel().0, Some(hub_tx));
    m.insecure = true;
    m.http = http_client(true);
    m.directory = BTreeMap::from([("r-1".into(), "ws://127.0.0.1:1".into()), ("r-2".into(), "ws://127.0.0.1:2".into())]);

    // Round 1 succeeds, then r-2 misses once before disconnect.
    m.insecure = false;
    m.http = http_client(false);
    m.directory = BTreeMap::from([("r-1".into(), "wss://127.0.0.1:1".into()), ("r-2".into(), "wss://127.0.0.1:2".into())]);
    m.on_measured(
        vec![probe("r-1", "wss://127.0.0.1:1", Some(10)), probe("r-2", "wss://127.0.0.1:2", Some(20))],
        MeasureKind::Round,
        Duration::from_millis(2),
    );
    let _ = hub_rx.try_recv().expect("initial state");
    m.on_measured(
        vec![probe("r-1", "wss://127.0.0.1:1", Some(10)), probe("r-2", "wss://127.0.0.1:2", None)],
        MeasureKind::Round,
        Duration::from_millis(2),
    );
    assert!(m.missed_since.contains_key("r-2"));

    // Disconnect for 2 minutes (< 15 m, so only missed_since triggers re-measure on HubUp), then reconnect.
    m.on_event(Event::HubDown);
    clock.advance_wall(Duration::from_secs(120));
    tokio::time::advance(Duration::from_secs(120)).await;
    let (hub_tx2, mut hub_rx2) = mpsc::unbounded_channel();
    m.on_event(Event::HubUp(hub_tx2));
    let on_up: Value = serde_json::from_str(&hub_rx2.try_recv().expect("HubUp report")).unwrap();
    assert_eq!(on_up["rtts"], json!({"r-1": 10, "r-2": 20}));
    assert!(m.missed_since.is_empty(), "pre-disconnect miss timestamps cleared on HubUp");
    assert!(
        m.measuring.begin(vec![("r-2".into(), "wss://127.0.0.1:2".into())]).0.is_empty(),
        "HubUp must evaluate should_measure_on_hub_up() before clearing missed_since"
    );
    // Let the spawned non-dialable probe exit and release Measuring (zero network I/O).
    for _ in 0..4 {
        tokio::task::yield_now().await;
    }

    // First miss after reconnecting must preserve r-2 and start a fresh 60 s window.
    let reconnect_miss_at = tokio::time::Instant::now();
    m.on_measured(
        vec![probe("r-1", "wss://127.0.0.1:1", Some(10)), probe("r-2", "wss://127.0.0.1:2", None)],
        MeasureKind::Round,
        Duration::from_millis(2),
    );
    assert_eq!(m.rtts.get("r-2"), Some(&20), "old RTT preserved on first miss after reconnect");
    assert_eq!(m.retry_at(), Some(reconnect_miss_at + RETRY_AFTER));
    assert!(hub_rx2.try_recv().is_err());

    // 60 s after reconnect miss, failing again drops r-2 and reports.
    tokio::time::advance(RETRY_AFTER).await;
    m.on_measured(
        vec![probe("r-2", "wss://127.0.0.1:2", None)],
        MeasureKind::Retry,
        Duration::from_millis(2),
    );
    assert!(!m.rtts.contains_key("r-2"), "r-2 dropped after fresh 60 s grace expired");
    assert_eq!(m.retry_at(), None);
    let dropped: Value = serde_json::from_str(&hub_rx2.try_recv().expect("drop reported")).unwrap();
    assert_eq!(dropped["rtts"], json!({"r-1": 10}));
}

#[tokio::test(start_paused = true)]
async fn retry_at_returns_none_when_in_flight_disconnected_or_removed_from_directory() {
    let (_dir, shared, _clock) = test_shared_with_clock("retry-at-guards", 1_000_000);
    let (hub_tx, _hub_rx) = mpsc::unbounded_channel();
    let mut m = new_test_manager(shared, mpsc::unbounded_channel().0, Some(hub_tx));
    m.insecure = true;
    m.http = http_client(true);
    m.directory = BTreeMap::from([("r-1".into(), "ws://127.0.0.1:1".into())]);
    m.rtts.insert("r-1".into(), 10);

    // Miss r-1 and advance to its 60 s deadline so retry_at() is due.
    m.on_measured(vec![probe("r-1", "ws://127.0.0.1:1", None)], MeasureKind::Round, Duration::from_millis(2));
    tokio::time::advance(RETRY_AFTER).await;
    assert!(m.retry_at().is_some(), "baseline: due relay schedules retry timer");

    // 1. Relay currently in flight -> retry_at() must be None (no spin loop).
    let (_targets, in_flight) = m.measuring.begin(vec![("r-1".into(), "ws://127.0.0.1:1".into())]);
    assert_eq!(m.retry_at(), None, "in-flight relay must not keep retry timer armed");
    drop(in_flight);
    assert!(m.retry_at().is_some());

    // 2. Disconnected from hub -> retry_at() must be None.
    m.on_event(Event::HubDown);
    assert_eq!(m.retry_at(), None, "disconnected manager must pause retry timer");
    let (hub_tx2, _hub_rx2) = mpsc::unbounded_channel();
    m.hub = Some(hub_tx2);
    assert!(m.retry_at().is_some());

    // 3. Removed from directory -> retry_at() must be None.
    m.on_event(Event::Hub(relay_set_directory(&[])));
    assert_eq!(m.retry_at(), None, "relay removed from directory must clear retry timer");
}

#[test]
fn hub_up_remeasure_policy_covers_recent_stale_backward_clock_and_missing_rtts() {
    let base_wall = 10_000_000u64;
    let (_dir, shared, clock) = test_shared_with_clock("hub-up-policy", base_wall);
    let (hub_tx, _hub_rx) = mpsc::unbounded_channel();
    let mut m = new_test_manager(shared, mpsc::unbounded_channel().0, Some(hub_tx));
    m.directory = BTreeMap::from([("r-1".into(), "ws://127.0.0.1:1".into()), ("r-2".into(), "ws://127.0.0.1:2".into())]);

    // Never measured yet -> must measure on HubUp.
    assert!(m.should_measure_on_hub_up());

    // After a complete round -> reconnecting 5 s later must NOT re-measure.
    m.rtts = BTreeMap::from([("r-1".into(), 10), ("r-2".into(), 20)]);
    m.last_measured_wall_ms = Some(base_wall);
    clock.advance_wall(Duration::from_secs(5));
    assert!(!m.should_measure_on_hub_up(), "recent round should not re-measure on reconnect");

    // 2 hours later by wall clock -> MUST re-measure.
    clock.set_wall(base_wall + 2 * 3600 * 1000);
    assert!(m.should_measure_on_hub_up(), "2 h wall elapsed must re-measure");

    // Wall clock jumped backwards -> must not panic/underflow and must re-measure.
    clock.set_wall(base_wall - 60_000);
    assert!(m.should_measure_on_hub_up(), "backward wall clock must re-measure safely");

    // Back within 5 s, but a listed relay lacks an RTT -> must re-measure.
    clock.set_wall(base_wall + 5_000);
    m.rtts.remove("r-2");
    assert!(m.should_measure_on_hub_up(), "missing RTT in directory must re-measure");

    // All RTTs present within 5 s, but an unresolved miss exists -> must re-measure.
    m.rtts.insert("r-2".into(), 20);
    m.missed_since.insert("r-2".into(), tokio::time::Instant::now());
    assert!(m.should_measure_on_hub_up(), "unresolved miss must re-measure");
}

#[test]
fn stale_origin_probe_is_discarded_without_writing_rtts() {
    let (_dir, shared, _clock) = test_shared_with_clock("origin-unit", 1_000_000);
    let mut m = new_test_manager(shared, mpsc::unbounded_channel().0, None);
    m.insecure = true;
    m.directory = BTreeMap::from([("r-1".into(), "ws://127.0.0.1:2".into())]);
    m.on_measured(
        vec![probe("r-1", "ws://127.0.0.1:1", Some(42))],
        MeasureKind::Round,
        Duration::from_millis(5),
    );
    assert!(!m.rtts.contains_key("r-1"), "stale origin result must not enter rtts");
}

#[test]
fn missed_batch_logs_debug_kind_without_names_or_addresses() {
    use std::io::Write;
    use tracing_subscriber::fmt::MakeWriter;

    #[derive(Clone, Default)]
    struct Buf(Arc<Mutex<Vec<u8>>>);
    struct Guard(Arc<Mutex<Vec<u8>>>);
    impl Write for Guard {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl<'a> MakeWriter<'a> for Buf {
        type Writer = Guard;
        fn make_writer(&'a self) -> Self::Writer {
            Guard(self.0.clone())
        }
    }

    let buf = Buf::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_ansi(false)
        .with_writer(buf.clone())
        .finish();
    let dispatch = tracing::Dispatch::new(subscriber);

    let (_dir, shared, _clock) = test_shared_with_clock("missed-log", 1_000_000);
    let (hub_tx, _hub_rx) = mpsc::unbounded_channel();
    let mut m = new_test_manager(shared, mpsc::unbounded_channel().0, Some(hub_tx));
    m.directory = BTreeMap::from([("r-1".into(), "ws://127.0.0.1:1001".into()), ("r-2".into(), "ws://127.0.0.1:1002".into())]);

    tracing::dispatcher::with_default(&dispatch, || {
        // All answered -> no debug log.
        m.on_measured(
            vec![
                probe("r-1", "ws://127.0.0.1:1001", Some(10)),
                probe("r-2", "ws://127.0.0.1:1002", Some(20)),
            ],
            MeasureKind::Round,
            Duration::from_millis(12),
        );
        assert!(
            String::from_utf8_lossy(&buf.0.lock().unwrap()).trim().is_empty(),
            "no debug log when all relays answered"
        );

        // Normal round with 1 miss -> kind="round", no relay names/addresses.
        m.on_measured(
            vec![probe("r-1", "ws://127.0.0.1:1001", Some(10)), probe("r-2", "ws://127.0.0.1:1002", None)],
            MeasureKind::Round,
            Duration::from_millis(45),
        );
        // Retry batch with 1 miss -> kind="retry", no relay names/addresses.
        m.on_measured(
            vec![probe("r-2", "ws://127.0.0.1:1002", None)],
            MeasureKind::Retry,
            Duration::from_millis(30),
        );
    });

    let output = String::from_utf8_lossy(&buf.0.lock().unwrap()).to_string();
    let lines: Vec<&str> = output.lines().collect();
    assert_eq!(lines.len(), 2, "{output}");
    assert!(
        lines[0].contains("DEBUG")
            && lines[0].contains("kind=\"round\"")
            && lines[0].contains("tried=2")
            && lines[0].contains("missed=1")
            && lines[0].contains("elapsed_ms=45"),
        "{}",
        lines[0]
    );
    assert!(
        lines[1].contains("DEBUG")
            && lines[1].contains("kind=\"retry\"")
            && lines[1].contains("tried=1")
            && lines[1].contains("missed=1")
            && lines[1].contains("elapsed_ms=30"),
        "{}",
        lines[1]
    );
    assert!(
        !output.contains("r-1") && !output.contains("r-2") && !output.contains("127.0.0.1") && !output.contains("ws://"),
        "{output}"
    );
}

// --- Loopback HTTP & end-to-end manager tests ---

#[tokio::test]
async fn ping_tolerates_a_single_failure() {
    for fail_probe in [1usize, 2] {
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        let addr = serve(axum::Router::new().route(
            "/v1/ping",
            get(move || {
                let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
                async move {
                    if n == fail_probe {
                        (axum::http::StatusCode::SERVICE_UNAVAILABLE, "busy")
                    } else {
                        (axum::http::StatusCode::OK, "ok")
                    }
                }
            }),
        ))
        .await;
        let http = http_client(true).unwrap();
        let ms = ping(&http, &format!("ws://{addr}"), true).await;
        assert!(ms.is_some(), "single 503 on probe #{fail_probe} should still yield an RTT");
        assert_eq!(hits.load(Ordering::SeqCst), 4);
    }
}

#[tokio::test]
async fn ping_returns_none_after_two_failures() {
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let addr = serve(axum::Router::new().route(
        "/v1/ping",
        get(move || {
            let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
            async move {
                if n == 2 || n == 3 {
                    (axum::http::StatusCode::SERVICE_UNAVAILABLE, "down")
                } else {
                    (axum::http::StatusCode::OK, "ok")
                }
            }
        }),
    ))
    .await;
    let http = http_client(true).unwrap();
    assert_eq!(ping(&http, &format!("ws://{addr}"), true).await, None);
    assert_eq!(hits.load(Ordering::SeqCst), 3, "aborts immediately on the second failure");
}

#[tokio::test(start_paused = true)]
async fn ping_times_out_at_two_and_a_half_seconds_per_probe() {
    let addr = serve(axum::Router::new().route(
        "/v1/ping",
        get(|| async {
            std::future::pending::<()>().await;
            "never"
        }),
    ))
    .await;

    let http = http_client(true).unwrap();
    let start = tokio::time::Instant::now();
    let res = ping(&http, &format!("ws://{addr}"), true).await;
    let elapsed = start.elapsed();

    assert_eq!(res, None);
    assert!(
        elapsed >= Duration::from_secs(5) && elapsed < Duration::from_secs(6),
        "expected ~5 s virtual elapsed for two 2.5 s timeouts, got {elapsed:?}"
    );
}

#[tokio::test]
async fn measure_pings_relays_concurrently() {
    let b_hits = Arc::new(AtomicUsize::new(0));
    let b_done = Arc::new(tokio::sync::Notify::new());
    let b_addr = serve(axum::Router::new().route(
        "/v1/ping",
        get({
            let hits = b_hits.clone();
            let done = b_done.clone();
            move || {
                let hits = hits.clone();
                let done = done.clone();
                async move {
                    if hits.fetch_add(1, Ordering::SeqCst) + 1 >= 4 {
                        done.notify_waiters();
                    }
                    "ok"
                }
            }
        }),
    ))
    .await;

    let a_addr = serve(axum::Router::new().route(
        "/v1/ping",
        get({
            let done = b_done.clone();
            let b_hits = b_hits.clone();
            move || {
                let done = done.clone();
                let b_hits = b_hits.clone();
                async move {
                    while b_hits.load(Ordering::SeqCst) < 4 {
                        done.notified().await;
                    }
                    "ok"
                }
            }
        }),
    ))
    .await;

    let (_dir, shared, _clock) = test_shared_with_clock("measure-concurrent", 1_000_000);
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let mut m = new_test_manager(shared, ev_tx, None);
    m.insecure = true;
    m.http = http_client(true);
    m.directory = BTreeMap::from([("r-a".into(), format!("ws://{a_addr}")), ("r-b".into(), format!("ws://{b_addr}"))]);
    m.measure();
    let ev = tokio::time::timeout(Duration::from_secs(5), ev_rx.recv())
        .await
        .expect("measurement round finished")
        .expect("event sent");
    m.on_event(ev);
    assert!(m.rtts.contains_key("r-a"), "r-a should have an RTT: {:?}", m.rtts);
    assert!(m.rtts.contains_key("r-b"), "r-b should have an RTT: {:?}", m.rtts);
}

#[tokio::test]
async fn measurement_round_emits_a_single_relay_state() {
    let mut entries = Vec::new();
    for i in 0..10 {
        let (addr, _) = counted_ping().await;
        entries.push((format!("r-{i:02}"), format!("ws://{addr}")));
    }
    let refs: Vec<(&str, &str)> = entries.iter().map(|(i, o)| (i.as_str(), o.as_str())).collect();

    let (_dir, shared, _clock) = test_shared_with_clock("single-report", 1_000_000);
    let mut tm = TestManager::spawn(shared.clone());
    let _ = tm.recv_relay_state().await;

    tm.handle.send(Event::Hub(relay_set_directory(&refs)));
    let state = tm.recv_relay_state().await;
    tm.wait_measured(1).await;
    assert_eq!(state["rtts"].as_object().unwrap().len(), 10);
    assert!(tm.drain_relay_states().is_empty(), "one measurement round must emit only one relay_state");
    shared.cancel.cancel();
}

#[tokio::test]
async fn concurrent_pings_are_capped_at_eight() {
    let in_flight = Arc::new(AtomicUsize::new(0));
    let max_in_flight = Arc::new(AtomicUsize::new(0));
    let arrived = Arc::new(AtomicUsize::new(0));
    let arrived_notify = Arc::new(tokio::sync::Notify::new());
    let released = Arc::new(AtomicBool::new(false));
    let release_notify = Arc::new(tokio::sync::Notify::new());

    let mut entries = Vec::new();
    for i in 0..16 {
        let first_hit = Arc::new(AtomicBool::new(false));
        let addr = serve(axum::Router::new().route(
            "/v1/ping",
            get({
                let first_hit = first_hit.clone();
                let in_flight = in_flight.clone();
                let max_in_flight = max_in_flight.clone();
                let arrived = arrived.clone();
                let arrived_notify = arrived_notify.clone();
                let released = released.clone();
                let release_notify = release_notify.clone();
                move || {
                    let first_hit = first_hit.clone();
                    let in_flight = in_flight.clone();
                    let max_in_flight = max_in_flight.clone();
                    let arrived = arrived.clone();
                    let arrived_notify = arrived_notify.clone();
                    let released = released.clone();
                    let release_notify = release_notify.clone();
                    async move {
                        if !first_hit.swap(true, Ordering::SeqCst) {
                            let cur = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                            max_in_flight.fetch_max(cur, Ordering::SeqCst);
                            arrived.fetch_add(1, Ordering::SeqCst);
                            arrived_notify.notify_waiters();
                            while !released.load(Ordering::SeqCst) {
                                release_notify.notified().await;
                            }
                            in_flight.fetch_sub(1, Ordering::SeqCst);
                        }
                        "ok"
                    }
                }
            }),
        ))
        .await;
        entries.push((format!("r-{i:02}"), format!("ws://{addr}")));
    }
    let refs: Vec<(&str, &str)> = entries.iter().map(|(i, o)| (i.as_str(), o.as_str())).collect();

    let (_dir, shared, _clock) = test_shared_with_clock("cap-eight", 1_000_000);
    let mut tm = TestManager::spawn(shared.clone());
    let _ = tm.recv_relay_state().await;

    tm.handle.send(Event::Hub(relay_set_directory(&refs)));
    tokio::time::timeout(Duration::from_secs(5), async {
        while arrived.load(Ordering::SeqCst) < 8 {
            arrived_notify.notified().await;
        }
    })
    .await
    .expect("8 relays concurrently in flight");

    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
    assert_eq!(in_flight.load(Ordering::SeqCst), 8, "at most 8 relays probed concurrently");

    released.store(true, Ordering::SeqCst);
    release_notify.notify_waiters();
    let state = tm.recv_relay_state().await;
    assert_eq!(state["rtts"].as_object().unwrap().len(), 16);
    assert_eq!(max_in_flight.load(Ordering::SeqCst), 8);
    shared.cancel.cancel();
}

#[tokio::test]
async fn missed_relay_keeps_previous_rtt_until_60s_retry_fails() {
    let fail_r2 = Arc::new(AtomicBool::new(false));
    let (r1_addr, r1_hits) = counted_ping().await;
    let (r2_addr, r2_hits) = toggle_ping(fail_r2.clone()).await;

    let (_dir, shared, _clock) = test_shared_with_clock("retry-drop", 1_000_000);
    let mut tm = TestManager::spawn(shared.clone());
    let initial = tm.recv_relay_state().await;
    assert_eq!(initial["rtts"], json!({}));

    let r1_origin = format!("ws://{r1_addr}");
    let r2_origin = format!("ws://{r2_addr}");
    tm.handle
        .send(Event::Hub(relay_set_directory(&[("r-1", &r1_origin), ("r-2", &r2_origin)])));
    let round1 = tm.recv_relay_state().await;
    tm.wait_measured(1).await;
    assert!(round1["rtts"].get("r-1").is_some());
    assert!(round1["rtts"].get("r-2").is_some());

    // Round 2: r-2 fails -> any emitted relay_state must still contain r-2.
    fail_r2.store(true, Ordering::SeqCst);
    tokio::time::pause();
    tokio::time::advance(MEASURE_EVERY).await;
    tokio::time::resume();
    tm.wait_measured(2).await;
    for state in tm.drain_relay_states() {
        assert!(state["rtts"].get("r-2").is_some(), "first miss must keep r-2: {state}");
    }
    assert_eq!(r1_hits.load(Ordering::SeqCst), 8);
    assert_eq!(r2_hits.load(Ordering::SeqCst), 6, "2 failures abort ping early");

    // 58 s later: retry must not have fired yet, and r-2 stays present in any report.
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(58)).await;
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert_eq!(r2_hits.load(Ordering::SeqCst), 6, "retry must not fire before 60 s");
    for state in tm.drain_relay_states() {
        assert!(state["rtts"].get("r-2").is_some(), "r-2 stays before 60 s: {state}");
    }

    // 60 s total: retry probes ONLY r-2, fails again -> r-2 dropped and reported.
    tokio::time::advance(Duration::from_secs(2)).await;
    tokio::time::resume();
    let seen = tm.recv_relay_state_until(|s| s["rtts"].get("r-2").is_none()).await;
    tm.wait_measured(3).await;
    let last = seen.last().unwrap();
    assert!(last["rtts"].get("r-1").is_some(), "r-1 stays: {last}");
    assert!(last["rtts"].get("r-2").is_none(), "r-2 dropped after 60 s retry failed: {last}");
    assert_eq!(r1_hits.load(Ordering::SeqCst), 8, "retry probes only missed relays");
    assert_eq!(r2_hits.load(Ordering::SeqCst), 8, "r-2 retried once");

    // Another 120 s (still < 15 min): no second retry for r-2.
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(120)).await;
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert_eq!(r2_hits.load(Ordering::SeqCst), 8, "no second retry after drop");
    shared.cancel.cancel();
}

#[tokio::test]
async fn retry_in_flight_colliding_with_directory_change_keeps_window_and_drops_on_fail() {
    let fail_r2 = Arc::new(AtomicBool::new(false));
    let gate_r2 = Arc::new(AtomicBool::new(false));
    let r2_hits = Arc::new(AtomicUsize::new(0));
    let retry_entered = Arc::new(AtomicBool::new(false));
    let retry_started = Arc::new(tokio::sync::Notify::new());
    let retry_release = Arc::new(AtomicBool::new(false));
    let retry_release_notify = Arc::new(tokio::sync::Notify::new());

    let (r1_addr, _) = counted_ping().await;
    let (r3_addr, _) = counted_ping().await;
    let r2_addr = serve(axum::Router::new().route(
        "/v1/ping",
        get({
            let fail = fail_r2.clone();
            let gate = gate_r2.clone();
            let hits = r2_hits.clone();
            let entered = retry_entered.clone();
            let started = retry_started.clone();
            let release = retry_release.clone();
            let release_notify = retry_release_notify.clone();
            move || {
                let fail = fail.clone();
                let gate = gate.clone();
                let hits = hits.clone();
                let entered = entered.clone();
                let started = started.clone();
                let release = release.clone();
                let release_notify = release_notify.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    if gate.load(Ordering::SeqCst) && !entered.swap(true, Ordering::SeqCst) {
                        started.notify_waiters();
                        while !release.load(Ordering::SeqCst) {
                            release_notify.notified().await;
                        }
                    }
                    if fail.load(Ordering::SeqCst) {
                        (axum::http::StatusCode::SERVICE_UNAVAILABLE, "down")
                    } else {
                        (axum::http::StatusCode::OK, "ok")
                    }
                }
            }
        }),
    ))
    .await;

    let (_dir, shared, _clock) = test_shared_with_clock("retry-collision", 1_000_000);
    let mut tm = TestManager::spawn(shared.clone());
    let _ = tm.recv_relay_state().await;

    let r1_origin = format!("ws://{r1_addr}");
    let r2_origin = format!("ws://{r2_addr}");
    let r3_origin = format!("ws://{r3_addr}");
    tm.handle
        .send(Event::Hub(relay_set_directory(&[("r-1", &r1_origin), ("r-2", &r2_origin)])));
    let _ = tm.recv_relay_state().await;
    tm.wait_measured(1).await;

    // Round 2: r-2 fails, starting its 60 s window.
    fail_r2.store(true, Ordering::SeqCst);
    tokio::time::pause();
    tokio::time::advance(MEASURE_EVERY).await;
    tokio::time::resume();
    tm.wait_measured(2).await;
    for state in tm.drain_relay_states() {
        assert!(state["rtts"].get("r-2").is_some(), "r-2 preserved on first miss: {state}");
    }

    // Arm gate and advance 60 s so r-2's retry starts and pauses mid-flight.
    gate_r2.store(true, Ordering::SeqCst);
    tokio::time::pause();
    tokio::time::advance(RETRY_AFTER).await;
    tokio::time::resume();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !retry_entered.load(Ordering::SeqCst) {
            retry_started.notified().await;
        }
    })
    .await
    .expect("r-2 retry entered in flight");

    // While r-2's retry is in flight, directory adds r-3 (starting a new primary round).
    // Measuring skips r-2; r-1 and r-3 complete, and r-2 stays in rtts until its retry ends.
    tm.handle.send(Event::Hub(relay_set_directory(&[
        ("r-1", &r1_origin),
        ("r-2", &r2_origin),
        ("r-3", &r3_origin),
    ])));
    let with_r3 = tm.recv_relay_state_until(|s| s["rtts"].get("r-3").is_some()).await;
    tm.wait_measured(3).await;
    for state in &with_r3 {
        assert!(state["rtts"].get("r-2").is_some(), "in-flight r-2 kept until retry finishes: {state}");
    }

    // Release r-2's in-flight retry: it fails at >= 60 s and must drop r-2 (directory change did NOT reset its window).
    retry_release.store(true, Ordering::SeqCst);
    retry_release_notify.notify_waiters();
    let dropped = tm.recv_relay_state_until(|s| s["rtts"].get("r-2").is_none()).await;
    tm.wait_measured(4).await;
    let last = dropped.last().unwrap();
    assert!(
        last["rtts"].get("r-1").is_some() && last["rtts"].get("r-3").is_some() && last["rtts"].get("r-2").is_none(),
        "{last}"
    );
    shared.cancel.cancel();
}

#[tokio::test]
async fn stale_origin_result_is_discarded_and_new_origin_remeasured() {
    let old_srv = GatedPing::start().await;
    let new_srv = GatedPing::start().await;

    let (_dir, shared, _clock) = test_shared_with_clock("origin-e2e", 1_000_000);
    let mut tm = TestManager::spawn(shared.clone());
    let _ = tm.recv_relay_state().await;

    let old_origin = format!("ws://{}", old_srv.addr);
    let new_origin = format!("ws://{}", new_srv.addr);
    tm.handle.send(Event::Hub(relay_set_directory(&[("r-1", &old_origin)])));
    old_srv.wait_first_hit().await;

    // Change r-1's origin while old_origin is still in flight.
    tm.handle.send(Event::Hub(relay_set_directory(&[("r-1", &new_origin)])));
    for _ in 0..32 {
        tokio::task::yield_now().await;
    }
    assert_eq!(new_srv.hits.load(Ordering::SeqCst), 0, "Measuring prevents concurrent probing of r-1");

    // Release old_origin: its result is discarded and new_origin is immediately re-measured.
    old_srv.release();
    new_srv.wait_first_hit().await;
    for state in tm.drain_relay_states() {
        assert!(
            state["rtts"].get("r-1").is_none(),
            "stale old-origin result must not be reported: {state}"
        );
    }

    // Release new_origin: now r-1 is reported.
    new_srv.release();
    let seen = tm.recv_relay_state_until(|s| s["rtts"].get("r-1").is_some()).await;
    assert!(seen.last().unwrap()["rtts"].get("r-1").is_some());
    assert_eq!(new_srv.hits.load(Ordering::SeqCst), 4);
    shared.cancel.cancel();
}

#[tokio::test]
async fn removed_directory_relay_is_not_retried() {
    let fail_r2 = Arc::new(AtomicBool::new(true));
    let (r1_addr, _) = counted_ping().await;
    let (r2_addr, r2_hits) = toggle_ping(fail_r2).await;

    let (_dir, shared, _clock) = test_shared_with_clock("removed-retry", 1_000_000);
    let mut tm = TestManager::spawn(shared.clone());
    let _ = tm.recv_relay_state().await;

    let r1_origin = format!("ws://{r1_addr}");
    let r2_origin = format!("ws://{r2_addr}");
    tm.handle
        .send(Event::Hub(relay_set_directory(&[("r-1", &r1_origin), ("r-2", &r2_origin)])));
    let state = tm.recv_relay_state().await;
    tm.wait_measured(1).await;
    assert!(state["rtts"].get("r-1").is_some());
    assert!(state["rtts"].get("r-2").is_none());
    assert_eq!(r2_hits.load(Ordering::SeqCst), 2);

    // Remove r-2 from directory (empty directory so no new round masks a stale miss entry).
    tm.handle.send(Event::Hub(relay_set_directory(&[])));
    for _ in 0..32 {
        tokio::task::yield_now().await;
    }

    tokio::time::pause();
    tokio::time::advance(RETRY_AFTER + Duration::from_secs(10)).await;
    for _ in 0..32 {
        tokio::task::yield_now().await;
    }
    assert_eq!(r2_hits.load(Ordering::SeqCst), 2, "removed relay must never be retried");
    shared.cancel.cancel();
}

#[tokio::test]
async fn offline_across_two_rounds_preserves_rtts_then_hub_up_remeasures_and_drops_after_60s() {
    let fail_r1 = Arc::new(AtomicBool::new(false));
    let fail_r2 = Arc::new(AtomicBool::new(false));
    let (r1_addr, r1_hits) = toggle_ping(fail_r1.clone()).await;
    let (r2_addr, r2_hits) = toggle_ping(fail_r2.clone()).await;

    let (_dir, shared, clock) = test_shared_with_clock("offline-two-rounds", 1_000_000);
    let mut tm = TestManager::spawn(shared.clone());
    let _ = tm.recv_relay_state().await;

    let r1_origin = format!("ws://{r1_addr}");
    let r2_origin = format!("ws://{r2_addr}");
    tm.handle
        .send(Event::Hub(relay_set_directory(&[("r-1", &r1_origin), ("r-2", &r2_origin)])));
    let round1 = tm.recv_relay_state().await;
    tm.wait_measured(1).await;
    assert!(round1["rtts"].get("r-1").is_some() && round1["rtts"].get("r-2").is_some());

    // Go offline (HubDown + both relays unreachable) across two full 15-minute rounds.
    tm.handle.send(Event::HubDown);
    fail_r1.store(true, Ordering::SeqCst);
    fail_r2.store(true, Ordering::SeqCst);
    for expected in [2usize, 3] {
        clock.advance_wall(MEASURE_EVERY);
        tokio::time::pause();
        tokio::time::advance(MEASURE_EVERY).await;
        tokio::time::resume();
        tm.wait_measured(expected).await;
    }

    // Reconnect: r-1 is back, r-2 is still unreachable.
    // Immediate HubUp report still has BOTH previous RTTs, and HubUp immediately triggers a fresh round.
    fail_r1.store(false, Ordering::SeqCst);
    let r1_before_up = r1_hits.load(Ordering::SeqCst);
    let r2_before_up = r2_hits.load(Ordering::SeqCst);
    tm.reconnect();
    let on_up = tm.recv_relay_state().await;
    assert!(
        on_up["rtts"].get("r-1").is_some() && on_up["rtts"].get("r-2").is_some(),
        "both RTTs must survive two offline rounds: {on_up}"
    );

    // HubUp immediately re-measured without waiting 15 minutes.
    tm.wait_measured(4).await;
    assert_eq!(r1_hits.load(Ordering::SeqCst), r1_before_up + 4);
    assert_eq!(r2_hits.load(Ordering::SeqCst), r2_before_up + 2);
    for state in tm.drain_relay_states() {
        assert!(state["rtts"].get("r-2").is_some(), "r-2 kept for 60 s after reconnect miss: {state}");
    }

    // 60 s later: r-2 is retried alone, fails again, and is now dropped and reported.
    tokio::time::pause();
    tokio::time::advance(RETRY_AFTER).await;
    tokio::time::resume();
    let seen = tm.recv_relay_state_until(|s| s["rtts"].get("r-2").is_none()).await;
    tm.wait_measured(5).await;
    let dropped = seen.last().unwrap();
    assert!(dropped["rtts"].get("r-1").is_some() && dropped["rtts"].get("r-2").is_none(), "{dropped}");
    assert_eq!(r1_hits.load(Ordering::SeqCst), r1_before_up + 4, "retry probes only r-2");
    assert_eq!(r2_hits.load(Ordering::SeqCst), r2_before_up + 4);
    shared.cancel.cancel();
}

#[tokio::test]
async fn hub_up_remeasures_after_two_hours_offline_but_not_right_after_measuring() {
    let (r1_addr, r1_hits) = counted_ping().await;

    let (_dir, shared, clock) = test_shared_with_clock("hub-up-wall", 10_000_000);
    let mut tm = TestManager::spawn(shared.clone());
    let _ = tm.recv_relay_state().await;

    let r1_origin = format!("ws://{r1_addr}");
    tm.handle.send(Event::Hub(relay_set_directory(&[("r-1", &r1_origin)])));
    let round1 = tm.recv_relay_state().await;
    tm.wait_measured(1).await;
    assert!(round1["rtts"].get("r-1").is_some());
    assert_eq!(r1_hits.load(Ordering::SeqCst), 4);

    // Reconnect 5 s later: reports existing RTT, does NOT re-measure.
    tm.handle.send(Event::HubDown);
    clock.advance_wall(Duration::from_secs(5));
    tm.reconnect();
    let quick_up = tm.recv_relay_state().await;
    assert!(quick_up["rtts"].get("r-1").is_some());
    for _ in 0..32 {
        tokio::task::yield_now().await;
    }
    assert_eq!(tm.measured_count.load(Ordering::SeqCst), 1, "must not re-measure right after a round");
    assert_eq!(r1_hits.load(Ordering::SeqCst), 4);

    // Simulate 2 hours of sleep (wall clock jumps +2 h, monotonic timer untouched): HubUp re-measures immediately.
    tm.handle.send(Event::HubDown);
    clock.advance_wall(Duration::from_secs(2 * 3600));
    tm.reconnect();
    let wake_up = tm.recv_relay_state().await;
    assert!(wake_up["rtts"].get("r-1").is_some());
    tm.wait_measured(2).await;
    assert_eq!(
        r1_hits.load(Ordering::SeqCst),
        8,
        "2 h offline must trigger immediate re-measure on HubUp"
    );
    shared.cancel.cancel();
}
