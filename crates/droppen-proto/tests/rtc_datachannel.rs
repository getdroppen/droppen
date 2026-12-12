//! The direct path's WebRTC peer (`droppen_proto::rtc`, on str0m) end to end
//! in one process: two peers over loopback with no STUN. One offers, the
//! other answers, both trickle their candidates, the DataChannel opens on a
//! loopback pair, messages of every size the direct path sends (up to a
//! Noise message, 65,535 bytes) go both ways whole and in order, and when
//! either side goes away the other hears it at once — also before any
//! message was sent, which str0m 0.26 reports only from inside `poll_output`.
//! A new pair then connects in the same process, as a device reconnecting
//! does.

#![cfg(feature = "rtc")]

use std::sync::atomic::Ordering;
use std::time::Duration;

use droppen_proto::path::sdp_fingerprint;
use droppen_proto::rtc::{Peer, PeerEvent, RtcOptions};

/// How long opening, a message or a closing notice may take.
const LIMIT: Duration = Duration::from_secs(15);
/// The largest message the direct path writes: one Noise transport message.
const LARGEST: usize = 65_535;

fn loopback() -> RtcOptions {
    RtcOptions {
        stun: Vec::new(),
        default_route: false,
        loopback: true,
        blackhole: None,
    }
}

/// Offer, answer and candidates until both sides' DataChannel is open.
async fn connect() -> (Peer, Peer) {
    let (mut a, offer) = Peer::offer(&loopback()).await.expect("an offer");
    let (mut b, answer) = Peer::answer(&offer, &loopback()).await.expect("an answer");
    assert_eq!(sdp_fingerprint(&offer).expect("the offer's fingerprint"), a.local_fp);
    assert_eq!(sdp_fingerprint(&answer).expect("the answer's fingerprint"), b.local_fp);
    assert_ne!(a.local_fp, b.local_fp, "each peer has a certificate of its own");
    a.control.answer(&answer);
    tokio::time::timeout(LIMIT, async {
        let (mut a_open, mut b_open) = (false, false);
        while !(a_open && b_open) {
            tokio::select! {
                Some(e) = a.events.recv() => match e {
                    PeerEvent::Candidate(Some(c)) => b.control.remote_candidate(&c),
                    PeerEvent::Open { pair } => { assert_loopback(pair); a_open = true }
                    PeerEvent::Closed(why) => panic!("the offering side closed: {why}"),
                    PeerEvent::Candidate(None) => {}
                },
                Some(e) = b.events.recv() => match e {
                    PeerEvent::Candidate(Some(c)) => a.control.remote_candidate(&c),
                    PeerEvent::Open { pair } => { assert_loopback(pair); b_open = true }
                    PeerEvent::Closed(why) => panic!("the answering side closed: {why}"),
                    PeerEvent::Candidate(None) => {}
                },
            }
        }
    })
    .await
    .expect("both sides open within the limit");
    (a, b)
}

fn assert_loopback(pair: Option<(std::net::SocketAddr, std::net::SocketAddr)>) {
    let (local, remote) = pair.expect("the open channel names its pair");
    assert!(local.ip().is_loopback() && remote.ip().is_loopback(), "{local} -> {remote}");
}

/// Message `i` of a run: its length cycles through `sizes`, and its bytes
/// say which message it is.
fn message(i: usize, sizes: &[usize]) -> Vec<u8> {
    (0..sizes[i % sizes.len()]).map(|j| (i * 31 + j) as u8).collect()
}

fn send(peer: &Peer, m: Vec<u8>) {
    // The owner counts what it hands over; the peer counts it down once SCTP
    // has taken it.
    peer.queued.fetch_add(m.len(), Ordering::Relaxed);
    peer.outgoing.send(m).expect("the peer is running");
}

async fn receive(peer: &mut Peer, i: usize, sizes: &[usize]) {
    let got = tokio::time::timeout(LIMIT, peer.messages.recv())
        .await
        .unwrap_or_else(|_| panic!("message {i} within the limit"))
        .expect("the channel is open");
    let want = message(i, sizes);
    assert_eq!(got.len(), want.len(), "message {i}'s length");
    assert!(got == want, "message {i} arrives whole and in order");
}

/// Why the other side went, as a peer reports it: its channel reset, or its
/// DTLS close_notify (which one comes first is str0m's business).
const GONE: [&str; 2] = ["the data channel closed", "the peer connection ended"];

async fn closed(peer: &mut Peer) -> String {
    tokio::time::timeout(LIMIT, async {
        loop {
            match peer.events.recv().await {
                Some(PeerEvent::Closed(why)) => return why,
                None => return "the events ended".to_string(),
                Some(_) => {}
            }
        }
    })
    .await
    .expect("the close is heard within the limit")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_data_channel_carries_every_size_both_ways_in_order_and_closes() {
    let (mut a, mut b) = connect().await;
    // Every size, both ways at once: message `i` each way, then `i + 1`.
    const SIZES: [usize; 6] = [1, 17, 1200, 16_384, 40_000, LARGEST];
    for i in 0..4 * SIZES.len() {
        send(&a, message(i, &SIZES));
        send(&b, message(i, &SIZES));
        tokio::join!(receive(&mut b, i, &SIZES), receive(&mut a, i, &SIZES));
    }
    // A burst: many messages in flight at once, well inside SCTP's buffer.
    const BURST: [usize; 3] = [1200, 300, 2400];
    for i in 0..40 {
        send(&a, message(i, &BURST));
        send(&b, message(i, &BURST));
    }
    for i in 0..40 {
        tokio::join!(receive(&mut b, i, &BURST), receive(&mut a, i, &BURST));
    }
    assert_eq!(a.queued.load(Ordering::Relaxed), 0, "everything given to the offering side reached SCTP");
    assert_eq!(b.queued.load(Ordering::Relaxed), 0, "everything given to the answering side reached SCTP");

    a.control.close();
    assert_eq!(closed(&mut a).await, "closed");
    let why = closed(&mut b).await;
    assert!(GONE.contains(&why.as_str()), "{why}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn either_side_going_before_any_message_is_heard_and_a_new_pair_connects() {
    // The offering side goes as soon as the channel is open.
    let (a, mut b) = connect().await;
    drop(a);
    let why = closed(&mut b).await;
    assert!(GONE.contains(&why.as_str()), "{why}");
    // The answering side likewise.
    let (mut a, b) = connect().await;
    drop(b);
    let why = closed(&mut a).await;
    assert!(GONE.contains(&why.as_str()), "{why}");

    let (mut a, mut b) = connect().await;
    const SIZES: [usize; 2] = [1, LARGEST];
    send(&b, message(0, &SIZES));
    receive(&mut a, 0, &SIZES).await;
    send(&a, message(1, &SIZES));
    receive(&mut b, 1, &SIZES).await;
}
