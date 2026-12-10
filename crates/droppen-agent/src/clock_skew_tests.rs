//! Mock-Hub async integration tests for clock-skew handling across:
//! - Agent Hub Link (including key-rotation safety: never fall back staged key on `clock_skew`),
//! - Aggregator Controller (`clock_skew` preserves keys/session, `nudge` does not break slow backoff, clock jump recovers),
//! - Aggregator Copies (`clock_skew` preserves session & store, slow backoff, clock jump recovers).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::ws::WebSocketUpgrade;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::Json;
use droppen_instance::paths::Paths;
use droppen_proto::chain::{Accept, Action, Assurance, ChainClock, ChainState, DeviceV3, Flags, KeyCommit, KeyCommits, Signer};
use droppen_proto::clock_skew::DualClock;
use droppen_proto::identity::{fingerprint, MachineIdentity};
use droppen_proto::keys::DhKeypair;
use droppen_proto::sig::{HubLogin, LoginRole};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::{watch, Notify};
use tokio_tungstenite::tungstenite::Message;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use crate::aggregator::{controller, copies, keys::HostKeys, live::LiveCopies, store::CopyStore, TestSwitch};
use crate::state::{AgentState, LinkEnrollment};
use crate::{AgentFiles, FileSeedStore, StagedSeed};

struct FakeDualClock {
    wall: AtomicU64,
    mono: AtomicU64,
}

impl FakeDualClock {
    fn new(wall: u64, mono: u64) -> Arc<Self> {
        Arc::new(Self {
            wall: AtomicU64::new(wall),
            mono: AtomicU64::new(mono),
        })
    }

    fn jump_wall(&self, wall: u64, mono: u64) {
        self.wall.store(wall, Ordering::SeqCst);
        self.mono.store(mono, Ordering::SeqCst);
    }
}

impl DualClock for FakeDualClock {
    fn wall_ms(&self) -> u64 {
        self.wall.load(Ordering::SeqCst)
    }

    fn mono_ms(&self) -> u64 {
        self.mono.load(Ordering::SeqCst)
    }
}

fn build_enrolled_state(hub: &str, me: &MachineIdentity) -> (AgentState, [u8; 32], u64) {
    let ak = ed25519_dalek::SigningKey::from_bytes(&[1; 32]);
    let admin_sk = ed25519_dalek::SigningKey::from_bytes(&[2; 32]);
    let admin_dh = DhKeypair::from_secret([3; 32]);
    let m2 = MachineIdentity::from_seed(&[10; 32]);

    let genesis = droppen_proto::chain::genesis3_draft(
        "a-1",
        ak.verifying_key().to_bytes(),
        DeviceV3 {
            id: "d-a".into(),
            sign_key: admin_sk.verifying_key().to_bytes(),
            dh_key: admin_dh.public(),
            flags: Flags { host: false, admin: true },
        },
        None,
        1,
    )
    .sign(&ak);
    let mut clock = ChainClock::history();
    let mut chain = ChainState::genesis(&genesis, None).unwrap();
    let mut entries = vec![genesis];
    let mut push = |action: Action| {
        let e = chain.draft(Signer::Device("d-a".into()), action, 2 + chain.seq()).sign(&admin_sk);
        chain.apply(&e, &mut clock).unwrap();
        entries.push(e);
    };
    for (id, m, key) in [("m-me", me, [0x11; 32]), ("m-2", &m2, [0x22; 32])] {
        push(Action::AddDevice3(DeviceV3 {
            id: id.into(),
            sign_key: m.sign_public(),
            dh_key: m.dh_public(),
            flags: Flags { host: true, admin: false },
        }));
        push(Action::KeyEpochs(KeyCommits {
            user: None,
            machines: vec![(
                id.into(),
                KeyCommit {
                    epoch: 0,
                    hash: droppen_proto::chain::machine_key_commit("a-1", id, 0, &key),
                },
            )],
        }));
    }
    push(Action::SetAccept {
        host: "m-2".into(),
        from: Accept::All,
    });

    let mut st = AgentState::enrolling(hub, "a-1", "m-me", fingerprint(&ak.verifying_key().to_bytes()), 1_000);
    assert!(st.absorb(&entries, 10_000).error.is_none());
    let head = st.chain.as_ref().unwrap().head();
    let seq = st.chain.as_ref().unwrap().seq();
    (st, head, seq)
}

async fn pump_until(mut cond: impl FnMut() -> bool) -> bool {
    for _ in 0..80 {
        if cond() {
            return true;
        }
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(50)).await;
    }
    cond()
}

/// Agent Hub Link with a staged rotation key:
/// - Receives `clock_skew` on first attempt -> MUST NOT fall back to old key,
///   MUST NOT set `st.rotation.refused_ms`, MUST NOT trigger `take_again`.
/// - Reports `refusal_code == Some("clock_skew")`, `clock_skew_ms`, `server_time_ms` in `Health`.
/// - Enters slow backoff (no retry at 5s).
/// - Wakes immediately on `DualClock` jump (>15s), retries with `staged_key` (or succeeds once unskewed),
///   and clears all clock-skew health fields upon login success.
#[tokio::test(start_paused = true)]
async fn agent_hub_link_clock_skew_preserves_staged_key_updates_health_and_recovers_on_jump() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::for_instance(dir.path().to_path_buf(), "hub-skew");
    let (old_identity, _) = crate::load_or_create(&paths).unwrap();
    let staged_seed = [0x42u8; 32];
    let staged_identity = MachineIdentity::from_seed(&staged_seed);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("ws://127.0.0.1:{}", listener.local_addr().unwrap().port());

    let (st, head, seq) = build_enrolled_state(&origin, &old_identity);
    let files = AgentFiles::of(&paths);
    let uuid = droppen_instance::identity::ensure(&paths).unwrap().uuid;
    FileSeedStore::for_instance(&files)
        .stage(&StagedSeed {
            uuid,
            seed: Zeroizing::new(staged_seed),
            nonce: [7; 16],
            chain_seq: seq,
            chain_head: head,
            assurance: Assurance::Auto,
            created_ms: 5_000,
            accepted_ms: Some(5_000),
        })
        .unwrap();

    let server_time = 1_700_000_000_000u64;
    let attempts = Arc::new(AtomicUsize::new(0));
    let old_key_tried = Arc::new(AtomicBool::new(false));
    let staged_key_seen = Arc::new(AtomicUsize::new(0));
    let hub_accept = Arc::new(AtomicBool::new(false));

    let attempts_srv = attempts.clone();
    let old_tried_srv = old_key_tried.clone();
    let staged_seen_srv = staged_key_seen.clone();
    let accept_srv = hub_accept.clone();
    let origin_srv = origin.clone();
    let old_pub = old_identity.sign_public();
    let staged_pub = staged_identity.sign_public();

    tokio::spawn(async move {
        let nonce = [0x55u8; 32];
        while let Ok((tcp, _)) = listener.accept().await {
            let attempts_c = attempts_srv.clone();
            let old_tried_c = old_tried_srv.clone();
            let staged_seen_c = staged_seen_srv.clone();
            let accept_c = accept_srv.clone();
            let origin_c = origin_srv.clone();
            tokio::spawn(async move {
                let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
                let challenge = json!({"t": "challenge", "nonce": droppen_base::text::hex(&nonce), "hub": origin_c, "version": 1});
                let _ = ws.send(Message::Text(challenge.to_string().into())).await;
                let Some(Ok(Message::Text(text))) = ws.next().await else { return };
                let v: Value = serde_json::from_str(text.as_str()).unwrap();
                if v["t"] != "login" {
                    return;
                }
                attempts_c.fetch_add(1, Ordering::SeqCst);
                let time_ms = v["time_ms"].as_u64().unwrap();
                let sig_bytes: [u8; 64] = droppen_base::text::unhex(v["sig"].as_str().unwrap()).unwrap().try_into().unwrap();
                let login = HubLogin {
                    role: LoginRole::Agent,
                    account: "a-1".into(),
                    id: "m-me".into(),
                    hub: origin_c.clone(),
                    nonce,
                    time_ms,
                };
                let is_staged = login.verify(&staged_pub, &sig_bytes);
                let is_old = login.verify(&old_pub, &sig_bytes);
                if is_staged {
                    staged_seen_c.fetch_add(1, Ordering::SeqCst);
                }
                if is_old {
                    old_tried_c.store(true, Ordering::SeqCst);
                }
                if !accept_c.load(Ordering::SeqCst) {
                    let err = json!({
                        "t": "error",
                        "code": "clock_skew",
                        "message": "clock out of sync",
                        "server_time_ms": server_time,
                    });
                    let _ = ws.send(Message::Text(err.to_string().into())).await;
                } else if is_staged {
                    // Hub rejects staged key as unknown (`denied`) so agent legitimately falls back to old key and signs in.
                    let err = json!({"t": "error", "code": "denied", "message": "unknown staged key"});
                    let _ = ws.send(Message::Text(err.to_string().into())).await;
                } else {
                    let ok = json!({"t": "welcome", "account": "a-1", "id": "m-me", "chain_seq": 0, "features": ["rotate/1"]});
                    let _ = ws.send(Message::Text(ok.to_string().into())).await;
                    while ws.next().await.is_some() {}
                }
            });
        }
    });

    let mut shared = crate::link::test_shared(
        &paths,
        st,
        old_identity,
        crate::streams::Handle::detached(),
        crate::rotation::no_restart(),
    );
    let clock = FakeDualClock::new(1_700_000_600_000, 10_000);
    Arc::get_mut(&mut shared).unwrap().dual_clock = clock.clone();

    let task = tokio::spawn(crate::link::run(shared.clone()));

    assert!(pump_until(|| attempts.load(Ordering::SeqCst) >= 1).await);
    // Give `run` a moment to record health after `connection()` returns.
    assert!(
        pump_until(|| shared.health.lock().unwrap().refusal_code.as_deref() == Some("clock_skew")).await,
        "health must record refusal_code=clock_skew"
    );

    // CRITICAL rotation safety assertions:
    assert_eq!(staged_key_seen.load(Ordering::SeqCst), 1, "staged key must be tried first");
    assert!(
        !old_key_tried.load(Ordering::SeqCst),
        "clock_skew MUST NEVER fall back from staged_key to old identity key"
    );
    assert!(
        shared.state.lock().unwrap().rotation.refused_ms.is_none(),
        "clock_skew must NOT set st.rotation.refused_ms"
    );
    {
        let h = shared.health.lock().unwrap();
        assert!(!h.connected);
        assert_eq!(h.refusal_code.as_deref(), Some("clock_skew"));
        assert_eq!(h.server_time_ms, Some(server_time));
        assert!(h.clock_skew_ms.is_some(), "clock_skew_ms must be computed");
    }

    // Pump 4s (80 * 50ms) across real loopback I/O: must remain in slow backoff (>= 15s),
    // no extra login attempt (kills 500ms / 1s fast-retry regressions).
    assert!(!pump_until(|| attempts.load(Ordering::SeqCst) >= 2).await, "must stay in slow backoff");
    assert!(!old_key_tried.load(Ordering::SeqCst));

    // Allow hub to accept (first rejecting staged key as `denied` -> then welcoming old key),
    // and trigger a DualClock jump (>15s) to wake slow backoff immediately.
    hub_accept.store(true, Ordering::SeqCst);
    clock.jump_wall(1_700_000_000_000, 20_000);
    tokio::time::advance(Duration::from_secs(10)).await;

    assert!(
        pump_until(|| shared.health.lock().unwrap().connected).await,
        "agent must wake on clock jump and connect"
    );
    {
        let h = shared.health.lock().unwrap();
        assert!(h.connected);
        assert_eq!(h.refusal_code, None);
        assert_eq!(h.clock_skew_ms, None);
        assert_eq!(h.server_time_ms, None);
        assert_eq!(h.refused, None);
        assert_eq!(h.error, None);
    }

    shared.cancel.cancel();
    let _ = task.await;
}

/// Aggregator controller on `401 clock_skew`:
/// - Does NOT call `forget_removed` (keys on disk stay intact).
/// - `nudge.notify_one()` does NOT interrupt slow backoff.
/// - `DualClock` jump (>15s) immediately interrupts slow backoff and recovers.
#[tokio::test(start_paused = true)]
async fn aggregator_controller_clock_skew_keeps_keys_ignores_nudge_and_wakes_on_jump() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::for_instance(dir.path().to_path_buf(), "ctrl-skew");
    let me = MachineIdentity::from_seed(&[9; 32]);

    // Pre-populate a host key on disk so we can prove `clock_skew` never deletes it.
    let mut keys = HostKeys::load(&paths, "a-1", "m-me").unwrap();
    keys.put("m-2", 0, &[0x22; 32]).unwrap();
    drop(keys);

    let session_hits = Arc::new(AtomicUsize::new(0));
    let skew_active = Arc::new(AtomicBool::new(true));
    let hits_srv = session_hits.clone();
    let skew_srv = skew_active.clone();

    let app = axum::Router::new()
        .route(
            "/v1/session/challenge",
            post(|| async { Json(json!({"nonce": droppen_base::text::hex(&[0x11; 32])})) }),
        )
        .route(
            "/v1/session",
            post(move || {
                let hits = hits_srv.clone();
                let skewed = skew_srv.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    if skewed.load(Ordering::SeqCst) {
                        (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({
                                "error": "clock_skew",
                                "message": "clock out of sync",
                                "server_time_ms": 1_700_000_000_000u64,
                            })),
                        )
                    } else {
                        (
                            StatusCode::OK,
                            Json(json!({
                                "account": "a-1",
                                "device": "m-me",
                                "token": "dev-session-token",
                                "expires_ms": u64::MAX,
                            })),
                        )
                    }
                }
            }),
        )
        .route("/v1/mailbox", get(|| async { Json(json!({"mail": []})) }))
        .route("/v1/me", get(|| async { Json(json!({"machines": [], "devices": []})) }));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("ws://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });

    let (st, _, _) = build_enrolled_state(&origin, &me);
    let cancel = CancellationToken::new();
    let status = Arc::new(Mutex::new(controller::Status::default()));
    let nudge = Arc::new(Notify::new());
    let (keys_out, _keys_rx) = watch::channel(None);
    let (_chain_tx, chain_rx) = watch::channel(0u64);
    let clock = FakeDualClock::new(1_700_000_600_000, 10_000);

    let env = controller::Env {
        paths: paths.clone(),
        identity: Arc::new(me),
        enrollment: Arc::new(LinkEnrollment(Arc::new(Mutex::new(st)))),
        switch: TestSwitch::on(),
        chain: chain_rx,
        cancel: cancel.clone(),
        status: status.clone(),
        timing: controller::Timing::default(),
        keys_out,
        nudge: nudge.clone(),
        may_sign_in: None,
        device_names: None,
    };
    let task = tokio::spawn(controller::run_with_clock(env, clock.clone()));

    assert!(pump_until(|| session_hits.load(Ordering::SeqCst) >= 1).await);
    assert!(
        pump_until(|| status.lock().unwrap().error.as_deref().is_some_and(|e| e.contains("clock skew"))).await,
        "controller status should report clock skew"
    );

    // Keys on disk must NOT be deleted (no `forget_removed`).
    assert!(
        HostKeys::load(&paths, "a-1", "m-me").unwrap().has("m-2", 0),
        "clock_skew must NOT delete aggregator host keys"
    );

    // Nudging during clock_skew slow backoff MUST NOT wake the controller!
    // Pump 4s (80 * 50ms) across real loopback HTTP I/O so any nudge-break or fast-retry mutation fails.
    nudge.notify_one();
    assert!(
        !pump_until(|| session_hits.load(Ordering::SeqCst) >= 2).await,
        "nudge must NOT interrupt clock_skew slow backoff"
    );

    // Disable skew on mock hub, trigger clock jump (>15s), advance 10s poll -> immediate recovery!
    skew_active.store(false, Ordering::SeqCst);
    clock.jump_wall(1_700_000_000_000, 20_000);
    tokio::time::advance(Duration::from_secs(10)).await;

    assert!(
        pump_until(|| status.lock().unwrap().signed_in && status.lock().unwrap().error.is_none()).await,
        "controller must recover immediately after clock jump"
    );
    assert_eq!(session_hits.load(Ordering::SeqCst), 2);
    cancel.cancel();
    let _ = task.await;
}

/// Aggregator copies on WS `/v1/client` `clock_skew`:
/// - Does NOT drop `copies.db` / `LiveCopies` (`drop_all` not called).
/// - Does NOT clear the held device session (`/v1/session` is minted once and reused).
/// - Enters slow backoff and wakes immediately upon `DualClock` jump (>15s).
#[tokio::test(start_paused = true)]
async fn aggregator_copies_clock_skew_preserves_session_and_copies_and_wakes_on_jump() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::for_instance(dir.path().to_path_buf(), "copies-skew");
    let me = MachineIdentity::from_seed(&[9; 32]);

    // Pre-create `copies.db` so we can verify it is preserved across clock_skew.
    let store = CopyStore::open(&paths, "a-1", "m-me", Box::new(|| true)).unwrap();
    drop(store);
    assert!(crate::aggregator::store::path(&paths).exists());

    let session_mints = Arc::new(AtomicUsize::new(0));
    let ws_logins = Arc::new(AtomicUsize::new(0));
    let skew_active = Arc::new(AtomicBool::new(true));

    let mints_srv = session_mints.clone();
    let ws_srv = ws_logins.clone();
    let skew_srv = skew_active.clone();

    let app = axum::Router::new()
        .route(
            "/v1/session/challenge",
            post(|| async { Json(json!({"nonce": droppen_base::text::hex(&[0x22; 32])})) }),
        )
        .route(
            "/v1/session",
            post(move || {
                let mints = mints_srv.clone();
                async move {
                    mints.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::OK,
                        Json(json!({
                            "account": "a-1",
                            "device": "m-me",
                            "token": "reusable-session-tok",
                            "expires_ms": u64::MAX,
                        })),
                    )
                }
            }),
        )
        .route(
            "/v1/client",
            get(move |ws: WebSocketUpgrade| {
                let logins = ws_srv.clone();
                let skewed = skew_srv.clone();
                async move {
                    ws.on_upgrade(move |mut socket| async move {
                        let challenge =
                            json!({"t": "challenge", "nonce": droppen_base::text::hex(&[0x33; 32]), "hub": "ws://127.0.0.1", "version": 1});
                        let _ = socket.send(axum::extract::ws::Message::Text(challenge.to_string().into())).await;
                        let _ = socket.recv().await;
                        logins.fetch_add(1, Ordering::SeqCst);
                        if skewed.load(Ordering::SeqCst) {
                            let err = json!({
                                "t": "error",
                                "code": "clock_skew",
                                "message": "clock out of sync",
                                "server_time_ms": 1_700_000_000_000u64,
                            });
                            let _ = socket.send(axum::extract::ws::Message::Text(err.to_string().into())).await;
                        } else {
                            let ok = json!({"t": "welcome", "account": "a-1", "id": "m-me", "chain_seq": 0});
                            let _ = socket.send(axum::extract::ws::Message::Text(ok.to_string().into())).await;
                            while socket.recv().await.is_some() {}
                        }
                    })
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("ws://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });

    let (st, _, _) = build_enrolled_state(&origin, &me);
    let mut hosts = BTreeMap::new();
    hosts.insert("m-2".into(), copies::Keys(vec![(0, [0x22; 32])]));
    let ring = Arc::new(copies::KeyRing {
        account: "a-1".into(),
        device: "m-me".into(),
        hosts,
    });
    let (_keys_tx, keys_rx) = watch::channel(Some(ring));
    let (_chain_tx, chain_rx) = watch::channel(0u64);
    let cancel = CancellationToken::new();
    let status = Arc::new(Mutex::new(copies::Status::default()));
    let clock = FakeDualClock::new(1_700_000_600_000, 10_000);

    let env = copies::Env {
        paths: paths.clone(),
        identity: Arc::new(me),
        enrollment: Arc::new(LinkEnrollment(Arc::new(Mutex::new(st)))),
        switch: TestSwitch::on(),
        chain: chain_rx,
        keys: keys_rx,
        nudge: Arc::new(Notify::new()),
        cancel: cancel.clone(),
        status: status.clone(),
        live: LiveCopies::new(),
        resync: None,
        may_sign_in: None,
    };
    let task = tokio::spawn(copies::run_with_clock(env, clock.clone()));

    assert!(pump_until(|| ws_logins.load(Ordering::SeqCst) >= 1).await);
    assert!(
        pump_until(|| status.lock().unwrap().error.as_deref().is_some_and(|e| e.contains("clock skew"))).await,
        "copies status should report clock skew"
    );
    assert!(
        crate::aggregator::store::path(&paths).exists(),
        "copies.db must not be deleted on clock_skew"
    );
    assert_eq!(session_mints.load(Ordering::SeqCst), 1);

    // Pump 4s (80 * 50ms) across real loopback WS I/O: still in slow backoff, no retry yet.
    assert!(
        !pump_until(|| ws_logins.load(Ordering::SeqCst) >= 2).await,
        "copies must stay in slow backoff"
    );

    // Resolve skew on hub and trigger DualClock jump (>15s).
    skew_active.store(false, Ordering::SeqCst);
    clock.jump_wall(1_700_000_000_000, 20_000);
    tokio::time::advance(Duration::from_secs(10)).await;

    assert!(
        pump_until(|| status.lock().unwrap().connected).await,
        "copies must wake immediately on clock jump and connect"
    );
    assert_eq!(ws_logins.load(Ordering::SeqCst), 2);
    assert_eq!(
        session_mints.load(Ordering::SeqCst),
        1,
        "held device session must be reused without re-minting after WS clock_skew"
    );

    cancel.cancel();
    let _ = task.await;
}

/// Turning the aggregator switch off during `clock_skew` slow backoff must wake
/// both `controller` and `copies` promptly (within the 10s poll interval, never
/// waiting out the 15s–600s backoff) so `keys_out` and in-memory `LiveCopies`
/// are cleared immediately without hitting the hub again.
#[tokio::test(start_paused = true)]
async fn aggregator_switch_off_during_clock_skew_exits_backoff_immediately() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::for_instance(dir.path().to_path_buf(), "switch-off-skew");
    let me = MachineIdentity::from_seed(&[10; 32]);

    // Seed copies.db with one session row so copies preloads it into LiveCopies.
    {
        let mut store = CopyStore::open(&paths, "a-1", "m-me", Box::new(|| true)).unwrap();
        let stream = droppen_proto::record::stream_id(&[0x22; 32], "claude", "s1").unwrap();
        let host = MachineIdentity::from_seed(&[11; 32]);
        let head = droppen_proto::record::StreamHead {
            stream,
            next_seq: 1,
            epoch: 0,
            link: [5; 32],
            time_ms: 1_000,
        }
        .sign(host.signing_key());
        store
            .put(&crate::aggregator::store::Row {
                host: "m-2".into(),
                kind: crate::aggregator::store::Kind::Status,
                name: String::new(),
                stream,
                epoch: 0,
                head: Some(head),
                state: Some(r#"{"online":true}"#.into()),
                too_large: false,
                head_key: Some(host.sign_public()),
                updated_ms: 1_000,
            })
            .unwrap();
    }

    let session_hits = Arc::new(AtomicUsize::new(0));
    let session_srv = session_hits.clone();
    let app = axum::Router::new()
        .route(
            "/v1/session/challenge",
            post(|| async { Json(json!({"nonce": droppen_base::text::hex(&[0x44; 32])})) }),
        )
        .route(
            "/v1/session",
            post(move || {
                let hits = session_srv.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({
                            "error": "clock_skew",
                            "message": "clock out of sync",
                            "server_time_ms": 1_700_000_000_000u64,
                        })),
                    )
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("ws://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });

    let (st, _, _) = build_enrolled_state(&origin, &me);
    let enrollment = Arc::new(LinkEnrollment(Arc::new(Mutex::new(st))));
    let switch = TestSwitch::on();
    let (_chain_tx, chain_rx) = watch::channel(0u64);
    let cancel = CancellationToken::new();

    // Seed controller with one host key so it publishes a non-empty KeyRing to copies.
    let mut initial_keys = HostKeys::load(&paths, "a-1", "m-me").unwrap();
    initial_keys.put("m-2", 0, &[0x22; 32]).unwrap();
    drop(initial_keys);
    let (keys_tx, keys_rx) = watch::channel(None);

    let ctrl_status = Arc::new(Mutex::new(controller::Status::default()));
    let copies_status = Arc::new(Mutex::new(copies::Status::default()));
    let live = LiveCopies::new();
    let clock = FakeDualClock::new(1_700_000_600_000, 10_000);

    let ctrl_task = tokio::spawn(controller::run_with_clock(
        controller::Env {
            paths: paths.clone(),
            identity: Arc::new(MachineIdentity::from_seed(&[10; 32])),
            enrollment: enrollment.clone(),
            switch: switch.clone(),
            chain: chain_rx.clone(),
            nudge: Arc::new(Notify::new()),
            cancel: cancel.clone(),
            status: ctrl_status.clone(),
            keys_out: keys_tx,
            timing: controller::Timing::default(),
            may_sign_in: None,
            device_names: None,
        },
        clock.clone(),
    ));

    let copies_task = tokio::spawn(copies::run_with_clock(
        copies::Env {
            paths: paths.clone(),
            identity: Arc::new(me),
            enrollment,
            switch: switch.clone(),
            chain: chain_rx,
            keys: keys_rx.clone(),
            nudge: Arc::new(Notify::new()),
            cancel: cancel.clone(),
            status: copies_status.clone(),
            live: live.clone(),
            resync: None,
            may_sign_in: None,
        },
        clock,
    ));

    // Wait until both controller and copies have hit clock_skew and entered slow backoff (>= 15s).
    assert!(
        pump_until(|| ctrl_status.lock().unwrap().error.as_deref().is_some_and(|e| e.contains("clock skew"))
            && copies_status.lock().unwrap().error.as_deref().is_some_and(|e| e.contains("clock skew")))
        .await,
        "both controller and copies must enter clock_skew backoff"
    );
    assert!(keys_rx.borrow().is_some(), "controller published host keys before switch-off");
    assert!(live.held() > 0, "copies preloaded status into LiveCopies before switch-off");
    // Let both tasks park inside the slow-backoff select loop before toggling the switch.
    tokio::time::advance(Duration::from_millis(100)).await;
    tokio::task::yield_now().await;
    let hits_before_off = session_hits.load(Ordering::SeqCst);

    // Owner disables aggregator while both tasks are inside slow backoff (15s–600s).
    switch.set(false);
    // Advance strictly less than the 15s minimum backoff (10s poll tick fires, never backoff expiry).
    tokio::time::advance(Duration::from_secs(10)).await;

    assert!(
        pump_until(|| !ctrl_status.lock().unwrap().running
            && keys_rx.borrow().is_none()
            && live.held() == 0
            && copies_status.lock().unwrap().error.is_none())
        .await,
        "turning aggregator off during clock_skew backoff must clear controller keys and LiveCopies within 10s: ctrl_running={}, keys_none={}, live_held={}, copies_err={:?}",
        ctrl_status.lock().unwrap().running,
        keys_rx.borrow().is_none(),
        live.held(),
        copies_status.lock().unwrap().error,
    );
    assert_eq!(
        session_hits.load(Ordering::SeqCst),
        hits_before_off,
        "turning aggregator off must not trigger extra hub sign-in retries"
    );

    cancel.cancel();
    let _ = ctrl_task.await;
    let _ = copies_task.await;
}
