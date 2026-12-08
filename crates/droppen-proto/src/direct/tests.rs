use super::*;
use crate::chain::tests::{fixture, h, sample_chain, Fixture};
use crate::chain::Attestation;
use crate::channel::{PathOptions, Session};
use crate::driver::Incoming;
use crate::frame::Frame;
use crate::handshake::{Accepted, AgentSide, FRESHNESS_MAX_AGE_MS};
use crate::mux::Role;
use crate::noise::ReplayGuard;
use std::sync::atomic::AtomicBool;
use std::sync::Mutex;

/// The agent's admission, as `agent::link` does it: its chain, live
/// clock, guard and attestations, under one lock.
struct TestAdmit {
    state: Mutex<(ChainState, ChainClock, ReplayGuard, Vec<Attestation>)>,
    key: DhKeypair,
}

impl Admit for TestAdmit {
    fn admit(&self, device: &str, bind: &DirectBinding, hello: &[u8]) -> Admission {
        let mut st = self.state.lock().unwrap();
        let (chain, clock, guard, attestations) = &mut *st;
        let side = AgentSide {
            chain,
            clock,
            guard,
            key: &self.key,
            machine: "m-1",
            policy: RekeyPolicy::default(),
            server_info: b"{}",
            attestations,
            freshness_max_age_ms: FRESHNESS_MAX_AGE_MS,
        };
        match handshake::accept_direct(side, device, bind, hello, now_ms()) {
            Ok(Accepted::Open { reply, transport, .. }) => Admission::Open { reply, transport },
            Ok(Accepted::Stale { reply, .. }) => Admission::Refused {
                reply: Some(reply),
                why: "stale".into(),
            },
            Ok(Accepted::NeedEntries { reply, .. }) => Admission::Refused {
                reply: Some(reply),
                why: "behind".into(),
            },
            Err(e) => Admission::Refused {
                reply: None,
                why: e.to_string(),
            },
        }
    }
}

struct World {
    f: Fixture,
    chain: ChainState,
    device: Channel,
    agent: Channel,
    relay_hash: [u8; 32],
    admit: Arc<TestAdmit>,
    /// Drop to close the agent's side of the hub channel (what
    /// `agent::link::drop_removed` does).
    agent_inbound: Option<mpsc::UnboundedSender<Frame>>,
}

fn binding(chain: &ChainState) -> Binding {
    Binding {
        account: chain.account().into(),
        device: "dev-0".into(),
        machine: "m-1".into(),
    }
}

/// A hub channel with paths between dev-0 and the agent, through an
/// in-process "hub" that adds 20 ms each way; the agent echoes terminal
/// bytes and serves the signaling stream.
async fn world(opts: RtcOptions) -> World {
    let f = fixture();
    let chain = ChainState::verify(&sample_chain(&f), None, &mut h()).unwrap();
    let attest = vec![Attestation::create(&chain, "dev-0", &f.devices[0].0, now_ms())];
    let admit = Arc::new(TestAdmit {
        state: Mutex::new((
            chain.clone(),
            ChainClock::live(now_ms(), chain.seq() + 1),
            ReplayGuard::new(600_000, 60_000, 64, 0),
            attest,
        )),
        key: DhKeypair::from_secret(*f.machine.1.secret()),
    });
    // The hub channel's handshake, as `link` does it.
    let (initiator, hello) = handshake::start(&chain, &f.devices[0].1, "dev-0", "m-1", now_ms(), b"droppen-devkit paths/1").unwrap();
    let (reply, agent_t) = {
        let mut st = admit.state.lock().unwrap();
        let (c, clock, guard, attestations) = &mut *st;
        let side = AgentSide {
            chain: c,
            clock,
            guard,
            key: &admit.key,
            machine: "m-1",
            policy: RekeyPolicy::default(),
            server_info: br#"{"features":["paths/1","direct/1"]}"#,
            attestations,
            freshness_max_age_ms: FRESHNESS_MAX_AGE_MS,
        };
        let Accepted::Open { reply, transport, .. } = handshake::accept(side, "dev-0", &hello, now_ms()).unwrap() else {
            panic!("open")
        };
        (reply, transport)
    };
    let (device_t, _) = handshake::finish(
        initiator,
        &mut chain.clone(),
        &mut ChainClock::live(now_ms(), 0),
        &reply,
        RekeyPolicy::default(),
        now_ms(),
    )
    .unwrap();
    let relay_hash = device_t.handshake_hash();
    let now = now_ms() * 1000;
    let d_session = Session::with_paths(7, device_t, Role::Initiator, PathOptions { probe_relay: true }, now);
    let a_session = Session::with_paths(7, *agent_t, Role::Responder, PathOptions::default(), now);
    let (d_out, d_out_rx) = mpsc::unbounded_channel();
    let (a_out, a_out_rx) = mpsc::unbounded_channel();
    let (d_in, d_in_rx) = mpsc::unbounded_channel();
    let (a_in, a_in_rx) = mpsc::unbounded_channel();
    let a_in_keep = a_in.clone();
    for (mut from, to) in [(d_out_rx, a_in), (a_out_rx, d_in)] {
        tokio::spawn(async move {
            while let Some(frame) = from.recv().await {
                let to = to.clone();
                // 20 ms on the hub, in order (each frame's delay overlaps the next's).
                let at = tokio::time::Instant::now() + Duration::from_millis(20);
                tokio::time::sleep_until(at).await;
                if to.send(frame).is_err() {
                    break;
                }
            }
        });
    }
    let (device, _d_acc) = Channel::spawn(d_session, d_in_rx, d_out);
    let (agent, mut a_acc) = Channel::spawn(a_session, a_in_rx, a_out);
    let ctx = Arc::new(AgentDirect {
        admit: admit.clone(),
        timeout: Duration::from_secs(5),
        opts,
        peers: Arc::new(Semaphore::new(4)),
        binding: binding(&chain),
        relay_hash,
    });
    let agent_handle = agent.clone();
    tokio::spawn(async move {
        while let Some(Incoming { class, meta, mut stream }) = a_acc.recv().await {
            let head = RequestHead::decode(&meta).unwrap();
            if class == StreamClass::Mux && head.path == SIGNAL_PATH {
                tokio::spawn(serve(stream, agent_handle.clone(), ctx.clone()));
            } else {
                tokio::spawn(async move {
                    while let Some(StreamEvent::Data(d)) = stream.recv().await {
                        if stream.send(&d).await.is_err() {
                            break;
                        }
                    }
                });
            }
        }
    });
    World {
        f,
        chain,
        device,
        agent,
        relay_hash,
        admit,
        agent_inbound: Some(a_in_keep),
    }
}

fn loopback(blackhole: Option<Arc<AtomicBool>>) -> RtcOptions {
    RtcOptions {
        stun: Vec::new(),
        default_route: false,
        loopback: true,
        blackhole,
    }
}

async fn try_direct(w: &World, sig: &mut Signaling, id: u32, opts: RtcOptions, timeout: Duration) -> Result<Attached, AttemptError> {
    let mut clock = ChainClock::live(now_ms(), w.chain.seq() + 1);
    let key = DhKeypair::from_secret(*w.f.devices[0].1.secret());
    attempt(
        sig,
        id,
        &w.device,
        DeviceDirect {
            chain: &w.chain,
            clock: &mut clock,
            key: &key,
            binding: binding(&w.chain),
            relay_hash: w.relay_hash,
            client: b"droppen-devkit paths/1",
            opts,
            timeout,
        },
    )
    .await
}

async fn type_and_collect(term: &mut Stream, keys: std::ops::Range<u8>, echoed: &mut Vec<u8>) {
    for k in keys {
        term.send(&[k]).await.unwrap();
        tokio::time::sleep(Duration::from_millis(3)).await;
        while let Ok(Some(StreamEvent::Data(d))) = tokio::time::timeout(Duration::from_millis(1), term.recv()).await {
            echoed.extend(d);
        }
    }
}

async fn collect_until(term: &mut Stream, n: usize, echoed: &mut Vec<u8>) {
    tokio::time::timeout(Duration::from_secs(15), async {
        while echoed.len() < n {
            match term.recv().await {
                Some(StreamEvent::Data(d)) => echoed.extend(d),
                other => panic!("{other:?}"),
            }
        }
    })
    .await
    .expect("every echo arrived");
}

/// The whole thing on real WebRTC peers in this process: the device
/// types into a terminal over the hub, a direct path comes up (signaling
/// inside the channel, Noise on the DataChannel) and carries the
/// keystrokes, then UDP stops mid-typing — every key is echoed once, in
/// order, and the channel is back on the hub.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keystrokes_survive_a_direct_path_that_goes_dark_mid_typing() {
    let dark = Arc::new(AtomicBool::new(false));
    let w = world(loopback(None)).await;
    let mut stats = w.device.path_stats();
    let mut term = w
        .device
        .open(StreamClass::Term, &RequestHead::get("/api/terminals/t/ws").encode().unwrap())
        .await
        .unwrap();
    let mut echoed = Vec::new();
    type_and_collect(&mut term, 0..40, &mut echoed).await;

    let mut sig = Signaling::open(&w.device).await.unwrap();
    let attached = try_direct(&w, &mut sig, 1, loopback(Some(dark.clone())), Duration::from_secs(5))
        .await
        .unwrap();
    assert!(attached.took < Duration::from_secs(5));
    tokio::time::timeout(Duration::from_secs(5), async {
        while !stats.borrow().direct || stats.borrow().direct_rtt_ms.is_none() {
            stats.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    let s = *stats.borrow();
    assert!(s.direct_rtt_ms.unwrap() < 15.0, "direct is faster than the 40 ms hub round trip: {s:?}");
    type_and_collect(&mut term, 40..120, &mut echoed).await;

    // UDP goes dark mid-typing.
    dark.store(true, Ordering::Relaxed);
    type_and_collect(&mut term, 120..200, &mut echoed).await;
    collect_until(&mut term, 200, &mut echoed).await;
    assert_eq!(echoed, (0..200u8).collect::<Vec<_>>(), "every key, once, in order");
    let s = *stats.borrow();
    assert!(!s.direct, "back on the hub: {s:?}");
    assert_eq!((s.ups, s.downs), (1, 1));
    drop(w.agent_inbound);
}

/// UDP blocked from the start: the attempt fails within its timeout and
/// the channel goes on over the hub as if nothing happened.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_udp_blocked_the_attempt_fails_and_the_hub_carries_on() {
    let w = world(loopback(None)).await;
    let mut term = w
        .device
        .open(StreamClass::Term, &RequestHead::get("/api/terminals/t/ws").encode().unwrap())
        .await
        .unwrap();
    let mut sig = Signaling::open(&w.device).await.unwrap();
    let blocked = loopback(Some(Arc::new(AtomicBool::new(true))));
    let err = try_direct(&w, &mut sig, 1, blocked, Duration::from_secs(3))
        .await
        .err()
        .expect("no direct path");
    assert!(matches!(err, AttemptError::Failed(_) | AttemptError::Bye(ByeReason::Failed, _)), "{err}");
    let mut echoed = Vec::new();
    type_and_collect(&mut term, 0..30, &mut echoed).await;
    collect_until(&mut term, 30, &mut echoed).await;
    assert_eq!(echoed, (0..30u8).collect::<Vec<_>>());
    assert!(!w.device.path_stats().borrow().direct);
    // And a later attempt, with UDP back, works.
    let attached = try_direct(&w, &mut sig, 2, loopback(None), Duration::from_secs(5)).await;
    assert!(attached.is_ok(), "{:?}", attached.err().map(|e| e.to_string()));
}

/// An offer whose SDP names a different certificate than the one stated
/// next to it (a swapped SDP) is refused by the agent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_agent_refuses_an_offer_with_a_tampered_fingerprint() {
    let w = world(loopback(None)).await;
    let mut sig = Signaling::open(&w.device).await.unwrap();
    let (_peer, offer) = Peer::offer(&loopback(None)).await.unwrap();
    let honest = crate::path::sdp_fingerprint(&offer).unwrap();
    let mut other = honest;
    other[0] ^= 0xff;
    let tampered = offer.replace(&crate::path::fingerprint_hex(&honest), &crate::path::fingerprint_hex(&other));
    sig.send(&Signal::Offer {
        id: 9,
        fp: honest,
        sdp: tampered,
    })
    .await
    .unwrap();
    let answer = tokio::time::timeout(Duration::from_secs(5), sig.incoming.recv()).await.unwrap().unwrap();
    assert!(
        matches!(
            answer,
            Signal::Bye {
                id: 9,
                reason: ByeReason::BadFingerprint,
                ..
            }
        ),
        "{answer:?}"
    );
}

/// The agent closes the channel of a device the chain no longer lists:
/// its direct path closes with it, and the device's next attempt is
/// refused by the same rules (here: the device is gone from the agent's
/// chain).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removed_devices_direct_path_closes_with_its_channel_and_cannot_return() {
    let mut w = world(loopback(None)).await;
    let mut sig = Signaling::open(&w.device).await.unwrap();
    let mut attached = try_direct(&w, &mut sig, 1, loopback(None), Duration::from_secs(5)).await.unwrap();
    // A refused re-attempt first: remove dev-0's standing at the agent by
    // dropping its attestations (stale) — refused, the path it has stays.
    w.admit.state.lock().unwrap().3.clear();
    let err = try_direct(&w, &mut sig, 2, loopback(None), Duration::from_secs(5))
        .await
        .err()
        .expect("refused");
    assert!(matches!(err, AttemptError::Failed(_) | AttemptError::Bye(ByeReason::Refused, _)), "{err}");
    // Now the agent closes the channel (the removal): the direct path goes too.
    w.agent.close(4403, "this device was removed from the account");
    drop(w.agent_inbound.take());
    let closed = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match attached.events.recv().await {
                Some(PeerEvent::Closed(_)) | None => return,
                _ => {}
            }
        }
    })
    .await;
    assert!(closed.is_ok(), "the device's direct path closed with the channel");
}
