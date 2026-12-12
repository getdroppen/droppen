//! What the direct path's WebRTC peer (`droppen_proto::rtc`) cannot hand to
//! SCTP yet waits until str0m's send buffer (`sctp_max_buffered_amount`,
//! 128 KiB unless configured) has room, and then goes out by itself: no later
//! write is needed to move it. A backlog past the buffer, handed over before
//! the channel opens or all at once after, arrives whole and in order; so do a
//! long run of small messages, and messages as large as the buffer itself.
//! Two peers over loopback, no STUN.

#![cfg(feature = "rtc")]

use std::sync::atomic::Ordering;
use std::time::Duration;

use droppen_proto::rtc::{Peer, PeerEvent, RtcOptions};
use str0m::RtcConfig;

/// How long opening, or a whole backlog, may take.
const LIMIT: Duration = Duration::from_secs(15);

/// str0m's SCTP send buffer, as the peer builds its `Rtc` (`RtcConfig::new()`).
fn send_buffer() -> usize {
    RtcConfig::new().sctp_max_buffered_amount()
}

/// The largest message the direct path writes: a kind byte and the largest
/// body `DcMessage::decode` takes.
const LARGEST_DIRECT: usize = 1 + droppen_proto::frame::MAX_PAYLOAD_LEN;

fn loopback() -> RtcOptions {
    RtcOptions {
        stun: Vec::new(),
        default_route: false,
        loopback: true,
        blackhole: None,
    }
}

/// Offer, answer and candidates until both sides' DataChannel is open;
/// `before` runs on each peer while neither channel is open yet.
async fn connect(before: impl Fn(&Peer)) -> (Peer, Peer) {
    let (mut a, offer) = Peer::offer(&loopback()).await.expect("an offer");
    let (mut b, answer) = Peer::answer(&offer, &loopback()).await.expect("an answer");
    before(&a);
    before(&b);
    a.control.answer(&answer);
    tokio::time::timeout(LIMIT, async {
        let (mut a_open, mut b_open) = (false, false);
        while !(a_open && b_open) {
            tokio::select! {
                Some(e) = a.events.recv() => match e {
                    PeerEvent::Candidate(Some(c)) => b.control.remote_candidate(&c),
                    PeerEvent::Open { .. } => a_open = true,
                    PeerEvent::Closed(why) => panic!("the offering side closed: {why}"),
                    PeerEvent::Candidate(None) => {}
                },
                Some(e) = b.events.recv() => match e {
                    PeerEvent::Candidate(Some(c)) => a.control.remote_candidate(&c),
                    PeerEvent::Open { .. } => b_open = true,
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

/// The lengths of a run: `total` bytes in messages of `size`, the last one
/// shorter if need be.
fn run(total: usize, size: usize) -> Vec<usize> {
    let mut sizes = vec![size; total / size];
    if !total.is_multiple_of(size) {
        sizes.push(total % size);
    }
    sizes
}

/// Message `i` of a run, `len` bytes that say which message it is.
fn message(i: usize, len: usize) -> Vec<u8> {
    (0..len).map(|j| (i * 31 + j) as u8).collect()
}

fn send_run(peer: &Peer, sizes: &[usize]) {
    for (i, &len) in sizes.iter().enumerate() {
        let m = message(i, len);
        // The owner counts what it hands over; the peer counts it down once
        // SCTP has taken it.
        peer.queued.fetch_add(m.len(), Ordering::Relaxed);
        peer.outgoing.send(m).expect("the peer is running");
    }
}

/// Every message of the run, whole and in order, within the limit, with
/// nothing more written.
async fn receive_run(peer: &mut Peer, sizes: &[usize]) {
    let total: usize = sizes.iter().sum();
    let mut arrived = 0;
    let all = tokio::time::timeout(LIMIT, async {
        for (i, &len) in sizes.iter().enumerate() {
            let got = peer.messages.recv().await.expect("the channel is open");
            assert!(got == message(i, len), "message {i} arrives whole and in order");
            arrived += got.len();
        }
    })
    .await;
    assert!(all.is_ok(), "{arrived} of {total} bytes arrived within the limit");
}

/// Both sides handed everything to SCTP.
fn drained(a: &Peer, b: &Peer) {
    assert_eq!(a.queued.load(Ordering::Relaxed), 0, "the offering side holds nothing back");
    assert_eq!(b.queued.load(Ordering::Relaxed), 0, "the answering side holds nothing back");
}

#[test]
fn the_direct_paths_largest_message_fits_the_send_buffer() {
    // A message larger than the buffer would never be taken.
    assert!(LARGEST_DIRECT <= send_buffer(), "{LARGEST_DIRECT} > {}", send_buffer());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_backlog_past_the_send_buffer_goes_out_without_another_write() {
    // 48 messages of 4 KiB, handed over before the channel opens: what fits
    // goes at once, the rest when the buffer drains.
    let early = run(196_608, 4096);
    // A mebibyte in the direct path's largest messages, all at once.
    let late = run(1 << 20, LARGEST_DIRECT);
    for sizes in [&early, &late] {
        assert!(sizes.iter().sum::<usize>() > send_buffer());
    }

    let (mut a, mut b) = connect(|peer| send_run(peer, &early)).await;
    tokio::join!(receive_run(&mut b, &early), receive_run(&mut a, &early));
    drained(&a, &b);

    send_run(&a, &late);
    send_run(&b, &late);
    tokio::join!(receive_run(&mut b, &late), receive_run(&mut a, &late));
    drained(&a, &b);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn small_messages_in_a_row_arrive_in_order() {
    let (mut a, mut b) = connect(|_| {}).await;
    // 1 to 97 bytes each, back to back, more than the buffer holds.
    let sizes: Vec<usize> = (0..6000).map(|i| 1 + i % 97).collect();
    assert!(sizes.iter().sum::<usize>() > send_buffer());
    send_run(&a, &sizes);
    send_run(&b, &sizes);
    tokio::join!(receive_run(&mut b, &sizes), receive_run(&mut a, &sizes));
    drained(&a, &b);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn messages_as_large_as_the_send_buffer_follow_one_another() {
    // Each waits until the buffer is empty: a refill at any fixed level above
    // zero would leave the second one waiting.
    let sizes = vec![send_buffer(); 4];
    let (mut a, mut b) = connect(|_| {}).await;
    send_run(&a, &sizes);
    send_run(&b, &sizes);
    tokio::join!(receive_run(&mut b, &sizes), receive_run(&mut a, &sizes));
    drained(&a, &b);
}
