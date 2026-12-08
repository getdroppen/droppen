use super::*;
use crate::chain::tests::{fixture, h, sample_chain};
use crate::chain::ChainState;
use crate::mux::Role;
use crate::noise::{Binding, Initiator, RekeyPolicy, Responder};

fn pair() -> (Session, Session) {
    let f = fixture();
    let chain = ChainState::verify(&sample_chain(&f), None, &mut h()).unwrap();
    let b = Binding {
        account: chain.account().into(),
        device: "dev-0".into(),
        machine: "m-1".into(),
    };
    let mut i = Initiator::new(&f.devices[0].1, &f.machine.1.public(), &b).unwrap();
    let mut r = Responder::new(&f.machine.1, &b).unwrap();
    r.read_hello(&i.write_hello(0, b"").unwrap()).unwrap();
    let (m2, rt) = r.write_reply(b"", RekeyPolicy::default(), 0).unwrap();
    let (it, _) = i.read_reply(&m2, RekeyPolicy::default(), 0).unwrap();
    (Session::new(1, it, Role::Initiator), Session::new(1, rt, Role::Responder))
}

/// Two channels wired back to back, like a hub that forwards everything.
fn wire() -> (Channel, mpsc::UnboundedReceiver<Incoming>, Channel, mpsc::UnboundedReceiver<Incoming>) {
    let (device, agent) = pair();
    let (d_out, mut d_out_rx) = mpsc::unbounded_channel();
    let (a_out, mut a_out_rx) = mpsc::unbounded_channel();
    let (d_in, d_in_rx) = mpsc::unbounded_channel();
    let (a_in, a_in_rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(f) = d_out_rx.recv().await {
            if a_in.send(f).is_err() {
                break;
            }
        }
    });
    tokio::spawn(async move {
        while let Some(f) = a_out_rx.recv().await {
            if d_in.send(f).is_err() {
                break;
            }
        }
    });
    let (dc, d_acc) = Channel::spawn(device, d_in_rx, d_out);
    let (ac, a_acc) = Channel::spawn(agent, a_in_rx, a_out);
    (dc, d_acc, ac, a_acc)
}

#[tokio::test]
async fn streams_flow_both_ways_through_running_channels() {
    let (device, _d_acc, _agent, mut a_acc) = wire();
    let mut s = device.open(StreamClass::Rpc, b"GET /api/sessions").await.unwrap();
    // More than a stream window and more than the hub window, to exercise both.
    let big = vec![7u8; 3 * 1024 * 1024];
    let writer = s.writer();
    let send = tokio::spawn(async move { writer.send(&big).await });
    let Incoming { class, meta, mut stream } = a_acc.recv().await.unwrap();
    assert_eq!((class, meta.as_slice()), (StreamClass::Rpc, &b"GET /api/sessions"[..]));
    let mut got = 0;
    while got < 3 * 1024 * 1024 {
        match stream.recv().await.unwrap() {
            StreamEvent::Data(d) => got += d.len(),
            other => panic!("{other:?}"),
        }
    }
    send.await.unwrap().unwrap();
    stream.send(b"pong").await.unwrap();
    stream.close(0);
    assert_eq!(s.recv().await, Some(StreamEvent::Data(b"pong".to_vec())));
    assert_eq!(s.recv().await, Some(StreamEvent::Closed(0)));
}

#[tokio::test]
async fn a_channel_that_loses_its_connection_closes_its_streams() {
    let (device, _agent) = pair();
    let (out, _out_rx) = mpsc::unbounded_channel();
    let (d_in, d_in_rx) = mpsc::unbounded_channel::<Frame>();
    let (channel, _acc) = Channel::spawn(device, d_in_rx, out);
    let mut s = channel.open(StreamClass::Term, b"t").await.unwrap();
    drop(d_in);
    assert_eq!(s.recv().await, Some(StreamEvent::Closed(crate::bridge::CLOSE_UPSTREAM)));
}

#[tokio::test]
async fn a_stream_this_end_closes_ends_for_its_reader_too() {
    let (device, _d_acc, _agent, mut a_acc) = wire();
    let mut s = device.open(StreamClass::Mux, b"/api/events").await.unwrap();
    s.send(b"sub").await.unwrap();
    let mut theirs = a_acc.recv().await.unwrap().stream;
    assert_eq!(theirs.recv().await, Some(StreamEvent::Data(b"sub".to_vec())));
    s.close(0);
    assert_eq!(theirs.recv().await, Some(StreamEvent::Closed(0)));
    assert_eq!(s.recv().await, Some(StreamEvent::Closed(0)), "the answer to our close");
    // Ending the channel ends everything on it.
    let mut other = device.open(StreamClass::Term, b"t").await.unwrap();
    device.close(1000, "bye");
    assert!(matches!(other.recv().await, Some(StreamEvent::Closed(1000))));
}

fn transports() -> (Transport, Transport) {
    let f = fixture();
    let chain = ChainState::verify(&sample_chain(&f), None, &mut h()).unwrap();
    let b = Binding {
        account: chain.account().into(),
        device: "dev-0".into(),
        machine: "m-1".into(),
    };
    let mut i = Initiator::new(&f.devices[0].1, &f.machine.1.public(), &b).unwrap();
    let mut r = Responder::new(&f.machine.1, &b).unwrap();
    r.read_hello(&i.write_hello(0, b"").unwrap()).unwrap();
    let (m2, rt) = r.write_reply(b"", RekeyPolicy::default(), 0).unwrap();
    let (it, _) = i.read_reply(&m2, RekeyPolicy::default(), 0).unwrap();
    (it, rt)
}

/// Two channels with paths, wired back to back through a "hub" that adds
/// `relay_delay` to every frame (in order).
fn wire_paths(relay_delay: Duration) -> (Channel, mpsc::UnboundedReceiver<Incoming>, Channel, mpsc::UnboundedReceiver<Incoming>) {
    let (it, rt) = transports();
    let now = now_us();
    let device = Session::with_paths(1, it, Role::Initiator, crate::channel::PathOptions { probe_relay: true }, now);
    let agent = Session::with_paths(1, rt, Role::Responder, crate::channel::PathOptions::default(), now);
    let (d_out, d_out_rx) = mpsc::unbounded_channel();
    let (a_out, a_out_rx) = mpsc::unbounded_channel();
    let (d_in, d_in_rx) = mpsc::unbounded_channel();
    let (a_in, a_in_rx) = mpsc::unbounded_channel();
    for (mut from, to) in [(d_out_rx, a_in), (a_out_rx, d_in)] {
        tokio::spawn(async move {
            while let Some(f) = from.recv().await {
                tokio::time::sleep(relay_delay).await;
                if to.send(f).is_err() {
                    break;
                }
            }
        });
    }
    let (dc, d_acc) = Channel::spawn(device, d_in_rx, d_out);
    let (ac, a_acc) = Channel::spawn(agent, a_in_rx, a_out);
    (dc, d_acc, ac, a_acc)
}

/// A DataChannel between the two drivers: `blackhole` drops everything
/// silently (a network that stopped carrying UDP); either owner ending
/// closes it for the other (a peer connection torn down). The receivers
/// say when each driver let its pipe go.
struct FakeDc {
    blackhole: Arc<std::sync::atomic::AtomicBool>,
    let_go: [oneshot::Receiver<()>; 2],
}

fn fake_dc() -> (DirectPipe, DirectPipe, FakeDc) {
    let blackhole = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (a_tx, a_tx_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let (b_tx, b_tx_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let (a_rx_tx, a_rx) = mpsc::unbounded_channel();
    let (b_rx_tx, b_rx) = mpsc::unbounded_channel();
    let a_queued = Arc::new(AtomicUsize::new(0));
    let b_queued = Arc::new(AtomicUsize::new(0));
    let mut let_go = Vec::new();
    for (mut from, to, queued) in [(a_tx_rx, b_rx_tx, a_queued.clone()), (b_tx_rx, a_rx_tx, b_queued.clone())] {
        let (gone_tx, gone_rx) = oneshot::channel();
        let_go.push(gone_rx);
        let blackhole = blackhole.clone();
        tokio::spawn(async move {
            while let Some(m) = from.recv().await {
                queued.fetch_sub(m.len(), Ordering::Relaxed);
                if !blackhole.load(Ordering::Relaxed) && to.send(m).is_err() {
                    break;
                }
            }
            // The driver dropped its sender: tear the "peer connection" down.
            let _ = gone_tx.send(());
        });
    }
    let [g0, g1]: [oneshot::Receiver<()>; 2] = let_go.try_into().unwrap();
    (
        DirectPipe {
            tx: a_tx,
            rx: a_rx,
            queued: a_queued,
        },
        DirectPipe {
            tx: b_tx,
            rx: b_rx,
            queued: b_queued,
        },
        FakeDc { blackhole, let_go: [g0, g1] },
    )
}

async fn wait_for(rx: &mut watch::Receiver<PathStats>, what: impl Fn(&PathStats) -> bool) -> PathStats {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if what(&rx.borrow()) {
                return *rx.borrow();
            }
            rx.changed().await.unwrap();
        }
    })
    .await
    .expect("the paths got there")
}

async fn type_keys(typer: &StreamWriter, keys: std::ops::Range<u8>) {
    for k in keys {
        typer.send(&[k]).await.unwrap();
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

/// An echoing terminal on the agent's side; the device's reader collects `n` bytes.
fn echo_terminal(mut a_acc: mpsc::UnboundedReceiver<Incoming>, mut term: Stream, n: usize) -> tokio::task::JoinHandle<Vec<u8>> {
    tokio::spawn(async move {
        let Incoming { mut stream, .. } = a_acc.recv().await.unwrap();
        while let Some(StreamEvent::Data(d)) = stream.recv().await {
            stream.send(&d).await.unwrap();
        }
    });
    tokio::spawn(async move {
        let mut echoed = Vec::new();
        while echoed.len() < n {
            match term.recv().await {
                Some(StreamEvent::Data(d)) => echoed.extend(d),
                other => panic!("{other:?} after {} bytes", echoed.len()),
            }
        }
        echoed
    })
}

/// Typing into a terminal while the channel moves to a direct path, and
/// while that path dies without a word mid-typing: every keystroke is
/// echoed exactly once, in order.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn typing_survives_a_switch_to_direct_and_its_silent_death() {
    let (device, _d_acc, agent, a_acc) = wire_paths(Duration::from_millis(5));
    let term = device.open(StreamClass::Term, b"t-1").await.unwrap();
    let typer = term.writer();
    let reader = echo_terminal(a_acc, term, 120);
    let mut d_stats = device.path_stats();
    let mut a_stats = agent.path_stats();
    type_keys(&typer, 0..30).await;

    let (d_pipe, a_pipe, dc) = fake_dc();
    let (dt, at) = transports();
    agent.attach_direct(at, a_pipe).unwrap();
    device.attach_direct(dt, d_pipe).unwrap();
    wait_for(&mut d_stats, |s| s.direct).await;
    type_keys(&typer, 30..60).await;
    let up = wait_for(&mut d_stats, |s| s.direct_rtt_ms.is_some()).await;
    assert!(up.direct_rtt_ms.unwrap() < 5.0, "the direct path is the fast one: {up:?}");

    // The network stops carrying the direct path; nobody says a word.
    dc.blackhole.store(true, Ordering::Relaxed);
    type_keys(&typer, 60..120).await;
    let echoed = tokio::time::timeout(Duration::from_secs(20), reader).await.unwrap().unwrap();
    assert_eq!(echoed, (0..120u8).collect::<Vec<_>>(), "every key, once, in order");
    let d = wait_for(&mut d_stats, |s| !s.direct).await;
    let a = wait_for(&mut a_stats, |s| !s.direct).await;
    assert_eq!((d.ups, d.downs), (1, 1));
    assert!(d.lanes.resent + a.lanes.resent > 0, "something was resent over the hub: {d:?} {a:?}");
    // Both let their pipes go, which tears the peer connection down.
    let [g0, g1] = dc.let_go;
    tokio::time::timeout(Duration::from_secs(5), async {
        g0.await.unwrap();
        g1.await.unwrap();
    })
    .await
    .unwrap();
}

/// A DataChannel that closes (the peer connection failed): the fallback is
/// at once, not after a timeout, and nothing is lost.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_closed_data_channel_falls_back_at_once() {
    let (device, _d_acc, agent, a_acc) = wire_paths(Duration::from_millis(2));
    let term = device.open(StreamClass::Term, b"t-1").await.unwrap();
    let typer = term.writer();
    let reader = echo_terminal(a_acc, term, 60);
    let mut d_stats = device.path_stats();
    let (d_pipe, a_pipe, _dc) = fake_dc();
    let (dt, at) = transports();
    agent.attach_direct(at, a_pipe).unwrap();
    device.attach_direct(dt, d_pipe).unwrap();
    wait_for(&mut d_stats, |s| s.direct).await;
    type_keys(&typer, 0..30).await;
    let started = std::time::Instant::now();
    agent.detach_direct(DownReason::Failed);
    wait_for(&mut d_stats, |s| !s.direct).await;
    assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
    type_keys(&typer, 30..60).await;
    let echoed = tokio::time::timeout(Duration::from_secs(10), reader).await.unwrap().unwrap();
    assert_eq!(echoed, (0..60u8).collect::<Vec<_>>());
}

/// The agent closes a channel (its device was removed from the chain,
/// `agent::link::drop_removed`): the channel's direct path goes with it —
/// the agent's driver lets its pipe go at once, and the device's side,
/// seeing its DataChannel close, stops using it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closing_a_channel_closes_its_direct_path() {
    let (device, _d_acc, agent, _a_acc) = wire_paths(Duration::from_millis(1));
    let mut d_stats = device.path_stats();
    let (d_pipe, a_pipe, dc) = fake_dc();
    let (dt, at) = transports();
    agent.attach_direct(at, a_pipe).unwrap();
    device.attach_direct(dt, d_pipe).unwrap();
    wait_for(&mut d_stats, |s| s.direct).await;
    agent.close(4403, "this device was removed from the account");
    let [device_side, agent_side] = dc.let_go;
    tokio::time::timeout(Duration::from_secs(2), agent_side)
        .await
        .expect("the agent let its direct pipe go")
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), device_side)
        .await
        .expect("and so did the device")
        .unwrap();
    assert!(device.is_closed() || !d_stats.borrow().direct);
}
