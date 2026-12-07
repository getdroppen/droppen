use super::*;
use crate::keys::DhKeypair;
use crate::mux::StreamClass;
use crate::noise::tests::binding;
use crate::noise::{Initiator, RekeyPolicy, Responder};
use crate::path::{DIRECT_TIMEOUT_MS, UNACKED_TIMEOUT_MS};
use crate::testing::bytes32;

fn transports(seed: u64) -> (Transport, Transport) {
    let device = DhKeypair::from_secret(bytes32(seed));
    let agent = DhKeypair::from_secret(bytes32(seed + 1));
    let mut i = Initiator::new(&device, &agent.public(), &binding()).unwrap();
    let mut r = Responder::new(&agent, &binding()).unwrap();
    r.read_hello(&i.write_hello(0, b"").unwrap()).unwrap();
    let (m2, rt) = r.write_reply(b"", RekeyPolicy::default(), 0).unwrap();
    let (it, _) = i.read_reply(&m2, RekeyPolicy::default(), 0).unwrap();
    (it, rt)
}

struct Pair {
    a: Session,
    b: Session,
    /// In flight on the hub, each way.
    relay: [VecDeque<Frame>; 2],
    /// In flight on the direct path, each way.
    direct: [VecDeque<Vec<u8>>; 2],
    got: [Vec<u8>; 2],
    now: u64,
}

impl Pair {
    fn new() -> Self {
        let (it, rt) = transports(1);
        Self {
            a: Session::with_paths(1, it, Role::Initiator, PathOptions { probe_relay: true }, 0),
            b: Session::with_paths(1, rt, Role::Responder, PathOptions::default(), 0),
            relay: [VecDeque::new(), VecDeque::new()],
            direct: [VecDeque::new(), VecDeque::new()],
            got: [Vec::new(), Vec::new()],
            now: 0,
        }
    }

    fn attach(&mut self) {
        let (it, rt) = transports(10);
        self.a.attach_direct(it, self.now).unwrap();
        self.b.attach_direct(rt, self.now).unwrap();
    }

    fn side(&mut self, i: usize) -> &mut Session {
        if i == 0 {
            &mut self.a
        } else {
            &mut self.b
        }
    }

    /// Everything each side can send, onto the wires.
    fn send_all(&mut self) {
        for i in 0..2 {
            let now = self.now;
            let room = Room { relay: true, direct: true };
            while let Some((wire, _)) = self.side(i).poll(now, room).unwrap() {
                match wire {
                    Wire::Relay(f) => self.relay[i].push_back(f),
                    Wire::Direct(m) => self.direct[i].push_back(m),
                }
            }
        }
    }

    fn take(&mut self, to: usize, events: Vec<MuxEvent>) {
        for e in events {
            if let MuxEvent::Data { data, .. } = e {
                self.got[to].extend(data);
            }
        }
    }

    /// Deliver one message from side `from`'s `via` wire.
    fn deliver(&mut self, from: usize, via: Via) -> bool {
        let to = 1 - from;
        let now = self.now;
        match via {
            Via::Relay => {
                let Some(Frame::Data { payload, .. }) = self.relay[from].pop_front() else {
                    return false;
                };
                let ev = self.side(to).receive_relay(&payload, now).unwrap();
                self.take(to, ev);
            }
            Via::Direct => {
                let Some(m) = self.direct[from].pop_front() else { return false };
                let ev = self.side(to).receive_direct(&m, now).unwrap();
                self.take(to, ev);
            }
        }
        true
    }
}

/// A terminal stream from a to b, open on both sides.
fn open_stream(p: &mut Pair) -> u32 {
    let sid = p.a.mux().open(StreamClass::Term, b"t").unwrap();
    p.send_all();
    while p.deliver(0, Via::Relay) {}
    sid
}

fn type_keys(p: &mut Pair, sid: u32, typed: &mut Vec<u8>, n: usize) {
    for _ in 0..n {
        let key = typed.len() as u8;
        p.a.mux().send(sid, &[key]).unwrap();
        typed.push(key);
        p.send_all();
    }
}

#[test]
fn keystrokes_cross_a_switch_to_direct_and_a_fallback_in_order() {
    let mut p = Pair::new();
    let sid = open_stream(&mut p);
    let mut typed = Vec::new();
    // On the hub only.
    type_keys(&mut p, sid, &mut typed, 20);
    assert!(p.direct[0].is_empty());
    // The direct path comes up while those 20 keystrokes are still on the hub.
    p.attach();
    type_keys(&mut p, sid, &mut typed, 30);
    assert_eq!((p.relay[0].len(), p.direct[0].len()), (20, 30));
    // The direct path is faster: everything on it arrives first, and is held.
    while p.deliver(0, Via::Direct) {}
    assert!(p.got[1].is_empty(), "nothing is handed up ahead of the gap");
    while p.deliver(0, Via::Relay) {}
    assert_eq!(p.got[1], typed, "in order once the hub's catch up");
    // Answers flow back over the direct path, acknowledgements with them.
    p.b.mux().send(sid, b"echo").unwrap();
    p.send_all();
    while p.deliver(1, Via::Direct) {}
    assert_eq!(p.got[0], b"echo");

    // Mid-typing the direct path dies: what is in flight on it is lost.
    type_keys(&mut p, sid, &mut typed, 15);
    assert_eq!(p.direct[0].len(), 15);
    p.direct[0].clear();
    p.now += (DIRECT_TIMEOUT_MS + 1) * 1000;
    p.a.tick(p.now);
    assert!(!p.a.direct_active(), "a noticed by the timeout");
    type_keys(&mut p, sid, &mut typed, 5);
    // b hears a `DOWN` over the hub first, then the resends, then the new keys.
    while p.deliver(0, Via::Relay) {}
    assert!(!p.b.direct_active(), "b stopped using it when told");
    assert_eq!(p.got[1], typed, "nothing lost, nothing twice, in order");
    assert_eq!(p.b.stats().lanes.duplicates, 0);
    assert_eq!(p.a.stats().lanes.resent, 15);
    assert_eq!((p.a.stats().ups, p.a.stats().downs), (1, 1));
    let events = p.b.take_events();
    assert!(events.contains(&PathEvent::DirectUp));
    assert!(events.iter().any(|e| matches!(
        e,
        PathEvent::DirectDown {
            reason: DownReason::Timeout,
            remote: true,
            ..
        }
    )));
}

#[test]
fn frames_the_direct_path_did_deliver_are_not_handed_up_twice() {
    let mut p = Pair::new();
    let sid = open_stream(&mut p);
    p.attach();
    for k in 0..10u8 {
        p.a.mux().send(sid, &[k]).unwrap();
    }
    p.send_all();
    // All of them arrive directly, but no acknowledgement makes it back.
    while p.deliver(0, Via::Direct) {}
    p.send_all();
    p.direct[1].clear();
    // b's DataChannel closes; a hears it over the hub and resends all ten.
    p.b.detach_direct(DownReason::Failed, true);
    p.send_all();
    while p.deliver(1, Via::Relay) {}
    assert!(!p.a.direct_active());
    p.send_all();
    while p.deliver(0, Via::Relay) {}
    assert_eq!(p.got[1], (0..10u8).collect::<Vec<_>>());
    assert_eq!(p.b.stats().lanes.duplicates, 10, "the resends were recognised and dropped");
}

#[test]
fn probes_measure_each_path_and_keep_the_direct_one_alive() {
    let mut p = Pair::new();
    open_stream(&mut p);
    p.attach();
    p.now = 1_000;
    p.a.tick(p.now);
    p.send_all();
    p.now = 3_500;
    while p.deliver(0, Via::Direct) {}
    while p.deliver(0, Via::Relay) {}
    p.send_all();
    p.now = 4_000;
    while p.deliver(1, Via::Direct) {}
    while p.deliver(1, Via::Relay) {}
    let s = p.a.stats();
    assert!(s.direct);
    assert_eq!(s.direct_rtt_ms, Some(3.0));
    assert_eq!(s.relay_rtt_ms, Some(3.0));
    // b probes only the direct path.
    assert_eq!(p.b.stats().relay_rtt_ms, None);
    // Probes keep it alive past the timeout, as long as answers come.
    for step in 1..=10u64 {
        p.now = 4_000 + step * DIRECT_PROBE_MS * 1000;
        p.a.tick(p.now);
        p.b.tick(p.now);
        for _ in 0..2 {
            p.send_all();
            while p.deliver(0, Via::Direct) || p.deliver(1, Via::Direct) {}
        }
    }
    assert!(p.a.direct_active() && p.b.direct_active());
    assert!(p.a.next_deadline_us(Room { relay: true, direct: true }).is_some());
}

/// A hub path that stops answering its probes says how long the oldest
/// has been out, and how long nothing has arrived — kept apart from its
/// last good round trip, which it never passes off as a new one.
#[test]
fn a_hub_path_that_stops_answering_its_probes_says_how_long() {
    let mut p = Pair::new();
    open_stream(&mut p);
    p.a.tick(p.now);
    p.send_all();
    p.now = 3_000;
    while p.deliver(0, Via::Relay) {}
    p.send_all();
    while p.deliver(1, Via::Relay) {}
    assert_eq!(p.a.stats().relay_rtt_ms, Some(3.0));
    assert_eq!(p.a.stats().relay_probe_age_ms, None, "nothing out");
    // The hub stops carrying anything: the probes queue up, unanswered.
    for at in [RELAY_PROBE_MS, 2 * RELAY_PROBE_MS, 3 * RELAY_PROBE_MS] {
        p.now = at * 1000;
        p.a.tick(p.now);
        p.send_all();
    }
    let s = p.a.stats();
    assert_eq!(s.relay_rtt_ms, Some(3.0), "the round trip measured, not the probe's age");
    assert_eq!(
        s.relay_probe_age_ms,
        Some((2 * RELAY_PROBE_MS) as f64),
        "the oldest unanswered probe's age"
    );
    assert_eq!(
        s.relay_quiet_ms,
        Some((3 * RELAY_PROBE_MS - 3) as f64),
        "nothing since the answer at 3 ms"
    );
    // When the hub carries again, the answers are round trips again.
    p.now = 4 * RELAY_PROBE_MS * 1000;
    p.a.tick(p.now);
    p.send_all();
    while p.deliver(0, Via::Relay) {}
    p.send_all();
    while p.deliver(1, Via::Relay) {}
    let s = p.a.stats();
    assert_eq!(s.relay_rtt_ms, Some(0.0), "measured afresh: the latest probe was answered at once");
    assert_eq!((s.relay_probe_age_ms, s.relay_quiet_ms), (None, None), "nothing out any more");
}

/// A hub probe that cannot leave (the hub window is spent, no credit comes
/// back) is timed from when it was queued: on a path that died while this
/// side was sending, it is the only probe out.
#[test]
fn a_hub_probe_that_cannot_leave_is_timed_from_when_it_was_queued() {
    let mut p = Pair::new();
    open_stream(&mut p);
    for at in [0, RELAY_PROBE_MS, 2 * RELAY_PROBE_MS] {
        p.now = at * 1000;
        p.a.tick(p.now);
    }
    assert_eq!(
        p.a.stats().relay_probe_age_ms,
        Some((2 * RELAY_PROBE_MS) as f64),
        "queued at 0, and still there"
    );
    // They leave; from then on they are timed from when they left.
    p.send_all();
    p.now = 3 * RELAY_PROBE_MS * 1000;
    p.a.tick(p.now);
    assert_eq!(p.a.stats().relay_probe_age_ms, Some(RELAY_PROBE_MS as f64));
}

/// A slow hub path — its probes' answers queued behind a download the link
/// carries one frame a second — keeps delivering: its oldest probe grows
/// old while the hub path is never quiet for long, and once the answers
/// arrive their round trips are what it says.
#[test]
fn a_slow_hub_path_that_keeps_delivering_is_never_quiet() {
    let mut p = Pair::new();
    let sid = open_stream(&mut p);
    p.a.tick(p.now);
    p.send_all();
    p.now = 3_000;
    while p.deliver(0, Via::Relay) {}
    p.send_all();
    while p.deliver(1, Via::Relay) {}
    for _ in 0..40 {
        p.b.mux().send(sid, &[7; 1000]).unwrap();
    }
    p.send_all();
    let (mut oldest, mut loudest) = (0.0f64, 0.0f64);
    for t in 1..=30u64 {
        p.now = t * 1_000_000;
        p.a.tick(p.now);
        p.send_all();
        // a's probes reach b at once; b answers behind its download.
        while p.deliver(0, Via::Relay) {}
        p.send_all();
        let s = p.a.stats();
        oldest = oldest.max(s.relay_probe_age_ms.unwrap_or(0.0));
        loudest = loudest.max(s.relay_quiet_ms.unwrap_or(0.0));
        // One frame a second reaches a.
        p.deliver(1, Via::Relay);
    }
    assert!(oldest >= (2 * RELAY_PROBE_MS) as f64, "a probe went {oldest} ms unanswered");
    assert!(loudest <= 1_000.0, "yet something arrived every second: {loudest} ms of quiet at most");
    assert_eq!(p.a.stats().relay_rtt_ms, Some(3.0), "no round trip measured meanwhile");
    while !p.relay[1].is_empty() {
        p.now += 1_000_000;
        p.deliver(1, Via::Relay);
    }
    let s = p.a.stats();
    assert!(
        s.relay_rtt_ms.unwrap() >= (2 * RELAY_PROBE_MS) as f64,
        "the late answer's round trip: {s:?}"
    );
    assert_eq!(s.relay_probe_age_ms, None, "every probe answered");
    assert_eq!(p.got[0].len(), 40 * 1000, "all of it arrived");
}

/// An acknowledgement that frees nothing sent on the direct path is no
/// progress on it: a peer still talking over the hub (it has not attached
/// the direct path, or already let it go) does not keep a dead one alive.
#[test]
fn an_acknowledgement_that_frees_nothing_is_no_progress_on_the_direct_path() {
    let mut p = Pair::new();
    let sid = open_stream(&mut p);
    // Only a has the direct path: b answers over the hub.
    let (it, _) = transports(10);
    p.a.attach_direct(it, p.now).unwrap();
    p.now = 1_000_000;
    let sent = p.now;
    p.a.mux().send(sid, b"k").unwrap();
    p.send_all();
    p.direct[0].clear(); // The keystroke was lost on the direct path.
    let mut at = sent + 200_000;
    while at < sent + (UNACKED_TIMEOUT_MS - 100) * 1000 {
        p.now = at;
        p.b.mux().send(sid, b".").unwrap();
        p.send_all();
        while p.deliver(1, Via::Relay) {}
        p.a.tick(p.now);
        at += 200_000;
    }
    assert!(p.a.direct_active(), "not yet");
    p.now = sent + (UNACKED_TIMEOUT_MS + 1) * 1000;
    p.a.tick(p.now);
    assert!(
        !p.a.direct_active(),
        "given up on time: acknowledgements that free nothing sent there did not keep it"
    );
}

#[test]
fn frames_that_go_unacknowledged_give_the_direct_path_up_before_the_silence_timeout() {
    let mut p = Pair::new();
    let sid = open_stream(&mut p);
    p.attach();
    p.now = 1_000_000;
    let sent = p.now;
    p.a.mux().send(sid, b"k").unwrap();
    p.send_all();
    p.direct[0].clear(); // The keystroke was lost and is never acknowledged…
    let deadline = p.a.next_deadline_us(Room { relay: true, direct: true }).unwrap();
    assert!(deadline <= p.now + UNACKED_TIMEOUT_MS * 1000 + 1, "a timer for it");
    // …while probes still come and go (the path is not silent): they say
    // the peer is there, not that the keystroke got through.
    p.now += 700_000;
    p.a.tick(p.now);
    p.b.tick(p.now);
    for _ in 0..2 {
        p.send_all();
        while p.deliver(0, Via::Direct) || p.deliver(1, Via::Direct) {}
    }
    p.now = sent + (UNACKED_TIMEOUT_MS - 100) * 1000;
    p.a.tick(p.now);
    assert!(p.a.direct_active(), "not yet");
    p.now += 200 * 1000;
    p.a.tick(p.now);
    assert!(!p.a.direct_active(), "given up after {UNACKED_TIMEOUT_MS} ms, not {DIRECT_TIMEOUT_MS}");
    p.send_all();
    while p.deliver(0, Via::Relay) {}
    assert_eq!(p.got[1], b"k", "and resent over the hub");
}

/// A direct path slowly draining a backlog (a cellular link slower than
/// what is put on it) is not dead, however long the backlog takes: the
/// peer's data keeps arriving and its acknowledgements keep freeing what
/// was sent, so neither side gives it up — even though b's oldest frame,
/// and a's keystroke (acknowledged behind b's backlog), wait far longer
/// than [`UNACKED_TIMEOUT_MS`].
#[test]
fn a_direct_path_that_drains_a_backlog_slowly_is_kept_both_ways() {
    let mut p = Pair::new();
    let sid = open_stream(&mut p);
    p.attach();
    let chunks = 40u8;
    for k in 0..chunks {
        p.b.mux().send(sid, &[k; 512]).unwrap();
    }
    p.send_all();
    let step_us = 100_000;
    for step in 1..=60u64 {
        p.now = step * step_us;
        if step == 2 {
            p.a.mux().send(sid, b"k").unwrap();
        }
        p.a.tick(p.now);
        p.b.tick(p.now);
        p.send_all();
        // b → a: one message per step; a → b: at once.
        p.deliver(1, Via::Direct);
        while p.deliver(0, Via::Direct) {}
        p.send_all();
        assert!(
            p.a.direct_active() && p.b.direct_active(),
            "still direct at {} ms: {:?} {:?}",
            p.now / 1000,
            p.a.stats(),
            p.b.stats()
        );
    }
    assert!(p.direct[1].is_empty(), "the backlog drained");
    let expected: Vec<u8> = (0..chunks).flat_map(|k| [k; 512]).collect();
    assert_eq!(p.got[0], expected, "every chunk, once, in order");
    assert_eq!(p.got[1], b"k");
    for s in [p.a.stats(), p.b.stats()] {
        assert_eq!((s.downs, s.lanes.resent), (0, 0), "nothing given up, nothing sent twice: {s:?}");
    }
}

#[test]
fn an_acknowledgement_with_no_room_to_go_sets_no_timer_and_one_with_room_ignores_the_unacked_limit() {
    let mut p = Pair::new();
    let sid = open_stream(&mut p);
    p.attach();
    p.now = 5_000_000;
    p.a.mux().send(sid, b"x").unwrap();
    p.send_all();
    while p.deliver(0, Via::Direct) {}
    // Its probe goes out now, the next in a second; and b owes an
    // acknowledgement, due in ACK_DELAY_MS.
    p.b.tick(p.now);
    let full = Room { relay: true, direct: false };
    let due = p.b.next_deadline_us(Room { relay: true, direct: true }).unwrap();
    assert!(due <= p.now + crate::path::ACK_DELAY_MS * 1000);
    assert!(
        p.b.next_deadline_us(full).is_none_or(|d| d > due),
        "no wake-up for an ack the direct path cannot take"
    );
    p.now += crate::path::ACK_DELAY_MS * 1000;
    assert!(p.b.poll(p.now, full).unwrap().is_none());
    let (wire, _) = p.b.poll(p.now, Room { relay: true, direct: true }).unwrap().expect("the ack");
    assert!(matches!(wire, Wire::Direct(_)));
}

/// A direct path's probes, unanswered for long (seconds late behind its
/// own traffic), push out only its own: the hub path's oldest probe stays,
/// and the hub path's age with it.
#[test]
fn a_direct_paths_probes_unanswered_for_long_push_out_only_its_own() {
    let (it, _) = transports(1);
    let (direct, mut peer) = transports(10);
    let mut a = Session::with_paths(1, it, Role::Initiator, PathOptions { probe_relay: true }, 0);
    a.attach_direct(direct, 0).unwrap();
    let room = Room { relay: true, direct: true };
    // The peer's probes keep the direct path up; nothing a sends is ever answered, on either path.
    for k in 0..=24u64 {
        let at = k * 1_000_000;
        a.tick(at);
        while a.poll(at, room).unwrap().is_some() {}
        let sealed = peer.seal(1, &Envelope::Probe { nonce: 1_000 + k }.encode()).unwrap();
        a.receive_direct(&DcMessage::Sealed(sealed).encode(), at).unwrap();
    }
    assert!(a.direct_active(), "the peer's probes kept it up");
    let out = a.paths.as_ref().unwrap().probes.len();
    assert!(out > MAX_PROBES, "more than MAX_PROBES out, all told: {out}");
    // The hub probe sent first (at 0) is still the one its age is measured from (as of the tick at 20 s).
    assert_eq!(a.stats().relay_probe_age_ms, Some(20_000.0));
}

#[test]
fn a_garbled_direct_message_drops_the_direct_path_not_the_channel() {
    let mut p = Pair::new();
    let sid = open_stream(&mut p);
    p.attach();
    p.a.mux().send(sid, b"x").unwrap();
    p.send_all();
    let mut m = p.direct[0].pop_front().unwrap();
    let last = m.len() - 1;
    m[last] ^= 1;
    assert_eq!(p.b.receive_direct(&m, 0).unwrap(), vec![]);
    assert!(!p.b.direct_active());
    // b told a over the hub; a resends "x" there.
    p.send_all();
    while p.deliver(1, Via::Relay) {}
    p.send_all();
    while p.deliver(0, Via::Relay) {}
    assert_eq!(p.got[1], b"x");
}

#[test]
fn a_session_without_paths_refuses_a_direct_path_and_speaks_plain_frames() {
    let (it, rt) = transports(1);
    let mut a = Session::new(1, it, Role::Initiator);
    let mut b = Session::new(1, rt, Role::Responder);
    let (d1, _) = transports(20);
    assert!(a.attach_direct(d1, 0).is_err());
    let sid = a.mux().open(StreamClass::Rpc, b"GET /").unwrap();
    a.mux().send(sid, b"hi").unwrap();
    let mut got = Vec::new();
    for f in a.flush(0).unwrap() {
        let Frame::Data { payload, .. } = f else { panic!() };
        got.extend(b.receive(&payload, 0).unwrap());
    }
    assert_eq!(got.len(), 2);
    assert_eq!(a.next_deadline_us(Room { relay: true, direct: true }), None);
}

/// A blob stream from a (the page) that b (the agent) answers with
/// `len` bytes, b pacing.
fn bulk_from_b(p: &mut Pair, len: usize) -> u32 {
    p.b.set_pacing(true);
    let sid = p.a.mux().open(StreamClass::Blob, b"GET /api/fs/download").unwrap();
    p.send_all();
    while p.deliver(0, Via::Relay) {}
    p.b.mux().send(sid, &vec![7; len]).unwrap();
    sid
}

/// One round trip of everything each way: what each side sends, half a
/// round trip on the wire, delivered (and read: stream credit handed back).
fn round(p: &mut Pair, sid: u32) {
    for _ in 0..2 {
        p.send_all();
        p.now += 35_000;
        for from in 0..2 {
            while p.deliver(from, Via::Relay) || p.deliver(from, Via::Direct) {}
        }
        let read = std::mem::take(&mut p.got[0]).len();
        p.a.mux().consumed(sid, read);
    }
}

/// Paced, a sender stops at its cap and follows its data with markers; the
/// answers bring the room back, and they touch nothing the paths' own
/// probes keep (no round trip, no event).
#[test]
fn a_paced_session_stops_at_its_cap_and_its_markers_bring_the_room_back() {
    let mut p = Pair::new();
    let sid = bulk_from_b(&mut p, 1 << 20);
    p.send_all();
    let sent: usize = p.relay[1]
        .iter()
        .map(|f| if let Frame::Data { payload, .. } = f { payload.len() } else { 0 })
        .sum();
    let pace = p.b.pace_stats().unwrap();
    assert!(sent <= crate::pace::FLOOR as usize + 1024, "the floor and its markers: {sent}");
    assert!(sent >= crate::pace::FLOOR as usize - 4096, "{sent}");
    assert!(pace.markers >= 4, "a lead marker, one every 16 KiB, and the tail: {pace:?}");
    assert_eq!(pace.inflight, sent as u64 - pace.markers as u64 * 26, "data less the markers' own bytes");
    // Nothing more until answers come.
    p.send_all();
    assert_eq!(p.relay[1].len(), pace.markers + 4);
    p.b.take_events();
    round(&mut p, sid);
    let after = p.b.pace_stats().unwrap();
    assert!(after.min_rtt_ms.is_some() && after.rate.is_some(), "{after:?}");
    assert_eq!(p.b.stats().relay_rtt_ms, None, "a marker's answer is not a probe's");
    assert!(p.b.take_events().is_empty(), "nor an event");
    for _ in 0..20 {
        round(&mut p, sid);
    }
    assert!(p.b.pace_stats().unwrap().inflight <= crate::pace::FLOOR, "{:?}", p.b.pace_stats());
    // Unpaced, the same session sends what the windows allow.
    let mut q = Pair::new();
    let sid = q.a.mux().open(StreamClass::Blob, b"GET /api/fs/download").unwrap();
    q.send_all();
    while q.deliver(0, Via::Relay) {}
    q.b.mux().send(sid, &vec![7; 1 << 20]).unwrap();
    q.send_all();
    let sent: usize = q.relay[1]
        .iter()
        .map(|f| if let Frame::Data { payload, .. } = f { payload.len() } else { 0 })
        .sum();
    assert!(sent >= 256 * 1024, "the stream's whole window: {sent}");
    assert_eq!(q.b.pace_stats(), None);
}

/// A paced side that mostly reads sends the multiplexer's credits for what
/// it read: they never wait for the cap, nor count against it — nothing
/// is out, no marker follows them.
#[test]
fn the_multiplexers_own_frames_do_not_count_against_the_cap() {
    let mut p = Pair::new();
    p.a.set_pacing(true);
    let sid = p.a.mux().open(StreamClass::Blob, b"GET /api/fs/download").unwrap();
    p.send_all();
    while p.deliver(0, Via::Relay) {}
    p.b.mux().send(sid, &vec![7; 2 << 20]).unwrap();
    for _ in 0..30 {
        round(&mut p, sid);
        let pace = p.a.pace_stats().unwrap();
        assert_eq!((pace.inflight, pace.markers), (0, 0), "{pace:?}");
    }
}

/// After a fallback the hub path's control (the `DOWN`, a probe) goes
/// ahead of the resends, and the resends ahead of anything new.
#[test]
fn after_a_fallback_the_hub_paths_control_goes_ahead_of_the_resends() {
    let mut p = Pair::new();
    let sid = open_stream(&mut p);
    p.attach();
    p.a.mux().send(sid, b"abc").unwrap();
    p.send_all();
    p.direct[0].clear();
    p.a.detach_direct(DownReason::Failed, true);
    p.now += 1_000;
    p.a.tick(p.now);
    p.a.mux().send(sid, b"d").unwrap();
    let paths = p.a.paths.as_ref().unwrap();
    assert!(matches!(paths.out_relay.front(), Some(Envelope::Down { .. })), "{:?}", paths.out_relay);
    assert!(matches!(paths.out_relay.get(1), Some(Envelope::Probe { .. })), "{:?}", paths.out_relay);
    assert_eq!(paths.resend_relay.len(), 1);
    // b reads them in that order: the probe answered before any resend arrived.
    p.send_all();
    assert_eq!(p.relay[0].len(), 4);
    p.deliver(0, Via::Relay);
    p.deliver(0, Via::Relay);
    assert!(
        p.got[1].is_empty() && !p.b.paths.as_ref().unwrap().out_relay.is_empty(),
        "a probe's answer queued"
    );
    while p.deliver(0, Via::Relay) {}
    assert_eq!(p.got[1], b"abcd", "the resend, then what is new");
}

/// What a fallback resends goes ahead of the pace and carries no markers
/// of its own: a paced sender puts one in every 16 KiB of it, so a peer
/// that paces never sees that much of its data unmarked and takes it for
/// an older peer's.
#[test]
fn resends_after_a_fallback_are_marked_every_sixteen_kib() {
    let mut p = Pair::new();
    let sid = bulk_from_b(&mut p, 0);
    p.attach();
    p.b.mux().send(sid, &vec![7; 96 * 1024]).unwrap();
    for _ in 0..20 {
        p.send_all();
        p.direct[1].clear();
        p.now += 1_000;
    }
    let unacked = p.b.paths.as_ref().unwrap().lanes.unacked_bytes();
    assert!(unacked >= 48 * 1024, "the direct path's floor unacknowledged: {unacked}");
    p.b.detach_direct(DownReason::Failed, true);
    p.send_all();
    // Read on the other side, in order: never more than 16 KiB (and a frame) between two probes.
    let (mut since, mut most, mut probes) = (0usize, 0usize, 0);
    while let Some(Frame::Data { payload, .. }) = p.relay[1].pop_front() {
        let before = p.a.paths.as_ref().unwrap().out_relay.len();
        p.a.receive_relay(&payload, p.now).unwrap();
        if p.a.paths.as_ref().unwrap().out_relay.len() > before {
            probes += 1;
            since = 0;
        } else {
            since += payload.len();
            most = most.max(since);
        }
    }
    assert!(probes >= 3, "{probes}");
    // A spacing and the (16 KiB blob) frame that crossed it, sealed.
    assert!(most <= 2 * 16 * 1024 + 1024, "{most}");
}

/// Each path keeps its own pace: a direct path starts from the hub path's
/// rate and measures its own round trip; back on the hub, its pace is
/// where it was.
#[test]
fn each_path_has_its_own_pace_and_a_new_one_starts_from_the_others_rate() {
    let mut p = Pair::new();
    let sid = bulk_from_b(&mut p, 4 << 20);
    for _ in 0..10 {
        round(&mut p, sid);
    }
    let relay = p.b.pace_stats().unwrap();
    assert!(relay.rate.is_some() && relay.min_rtt_ms.is_some(), "{relay:?}");
    p.attach();
    let direct = p.b.pace_stats().unwrap();
    assert_eq!((direct.rate, direct.min_rtt_ms, direct.cap), (relay.rate, None, crate::pace::FLOOR));
    round(&mut p, sid);
    let direct = p.b.pace_stats().unwrap();
    assert!(direct.min_rtt_ms.is_some(), "its own round trip: {direct:?}");
    p.b.detach_direct(DownReason::Closed, true);
    let back = p.b.pace_stats().unwrap();
    assert_eq!(back.min_rtt_ms, relay.min_rtt_ms);
    for _ in 0..5 {
        round(&mut p, sid);
    }
    assert!(p.b.pace_stats().unwrap().inflight <= crate::pace::FLOOR + crate::pace::HEADROOM);
}

/// The direct path's deadlines under load, over an access link both paths
/// share, on a clock the test moves: the ports of the page's
/// `web/test/direct-load.test.ts` (a field report: a 1 Mbit/s link, the
/// direct path's round trip measured idle at 41–82 ms, given up after
/// 1.5 s "without progress" again and again while it was only full).
mod load {
    use super::*;
    use crate::flow::INITIAL_CREDIT;
    use crate::frame::MAX_PAYLOAD_LEN;
    use crate::path::DIRECT_TIMEOUT_MAX_MS;

    /// How far the clock moves at a time (µs).
    const STEP_US: u64 = 10_000;
    /// 1 Mbit/s, in bytes a millisecond.
    const MBIT: f64 = 125.0;
    /// What SCTP, DTLS, UDP and IP (or the WebSocket) add to a message.
    const OVERHEAD: usize = 60;
    /// What a DataChannel's owner takes before it holds new frames back (`driver::DIRECT_BUDGET`).
    const BUDGET: usize = 1024 * 1024;
    /// Three answers, so that a stream's window is not what holds a transfer back.
    const STREAMS: usize = 3;

    enum Msg {
        Relay(Vec<u8>),
        Direct(Vec<u8>),
    }

    impl Msg {
        fn via(&self) -> Via {
            match self {
                Msg::Relay(_) => Via::Relay,
                Msg::Direct(_) => Via::Direct,
            }
        }
    }

    /// One direction of the access link both paths share: one FIFO,
    /// `bytes_per_ms` through it (nothing while `stalled`), then
    /// `delay_us` on the way; a message arrives whole once its last byte
    /// is through. Traffic the channel does not carry is what it takes of
    /// `bytes_per_ms`.
    struct Lane {
        bytes_per_ms: f64,
        delay_us: u64,
        stalled: bool,
        queue: VecDeque<(f64, Msg)>,
        flying: VecDeque<(u64, Msg)>,
        cut_direct: bool,
    }

    impl Lane {
        fn new(bytes_per_ms: f64) -> Self {
            Self {
                bytes_per_ms,
                delay_us: 25_000,
                stalled: false,
                queue: VecDeque::new(),
                flying: VecDeque::new(),
                cut_direct: false,
            }
        }

        fn put(&mut self, msg: Msg) {
            if self.cut_direct && msg.via() == Via::Direct {
                return;
            }
            let len = match &msg {
                Msg::Relay(m) | Msg::Direct(m) => m.len(),
            };
            self.queue.push_back(((len + OVERHEAD) as f64, msg));
        }

        fn step(&mut self, now_us: u64) {
            if self.stalled {
                return;
            }
            let mut budget = self.bytes_per_ms * (STEP_US / 1000) as f64;
            while budget > 0.0 {
                let Some((left, _)) = self.queue.front_mut() else { break };
                let take = budget.min(*left);
                *left -= take;
                budget -= take;
                if *left > 0.0 {
                    break;
                }
                let (_, msg) = self.queue.pop_front().expect("front");
                self.flying.push_back((now_us + self.delay_us, msg));
            }
        }

        fn due(&mut self, now_us: u64) -> Vec<Msg> {
            let mut out = Vec::new();
            while self.flying.front().is_some_and(|(at, _)| *at <= now_us) {
                out.push(self.flying.pop_front().expect("front").1);
            }
            out
        }

        /// A DataChannel's buffered amount: what of the direct path's is not through yet.
        fn buffered_direct(&self) -> usize {
            self.queue
                .iter()
                .filter_map(|(_, m)| match m {
                    Msg::Direct(m) => Some(m.len()),
                    Msg::Relay(_) => None,
                })
                .sum()
        }

        /// The direct path is gone this way, with what it had on the link.
        fn kill_direct(&mut self) {
            self.cut_direct = true;
            self.queue.retain(|(_, m)| m.via() == Via::Relay);
            self.flying.retain(|(_, m)| m.via() == Via::Relay);
        }
    }

    /// A direct path given up, by which side, when, and how (`why`).
    struct Down {
        side: usize,
        at_us: u64,
        remote: bool,
        why: &'static str,
    }

    /// A device (`a`) and an agent (`b`) on one channel, over `down`
    /// (agent → device) and `up`: each side's hub window is
    /// `INITIAL_CREDIT`, its DataChannel takes new frames under `BUDGET`,
    /// and both read every stream as data comes.
    struct Sim {
        now: u64,
        a: Session,
        b: Session,
        down: Lane,
        up: Lane,
        got: [usize; 2],
        downs: Vec<Down>,
        relay_out: [usize; 2],
    }

    impl Sim {
        fn new(bytes_per_ms: f64) -> Self {
            let (it, rt) = transports(1);
            Self {
                now: 0,
                a: Session::with_paths(1, it, Role::Initiator, PathOptions { probe_relay: true }, 0),
                b: Session::with_paths(1, rt, Role::Responder, PathOptions::default(), 0),
                down: Lane::new(bytes_per_ms),
                up: Lane::new(bytes_per_ms),
                got: [0, 0],
                downs: Vec::new(),
                relay_out: [0, 0],
            }
        }

        fn attach(&mut self) {
            let (it, rt) = transports(10);
            self.a.attach_direct(it, self.now).unwrap();
            self.b.attach_direct(rt, self.now).unwrap();
        }

        fn side(&mut self, i: usize) -> &mut Session {
            if i == 0 {
                &mut self.a
            } else {
                &mut self.b
            }
        }

        fn take(&mut self, i: usize, events: Vec<MuxEvent>) {
            for e in events {
                if let MuxEvent::Data { sid, data } = e {
                    self.got[i] += data.len();
                    self.side(i).mux().consumed(sid, data.len());
                }
            }
        }

        fn pump(&mut self) {
            for i in 0..2 {
                loop {
                    let lane = if i == 0 { &self.up } else { &self.down };
                    let room = Room {
                        relay: self.relay_out[i] + MAX_PAYLOAD_LEN <= INITIAL_CREDIT as usize,
                        direct: lane.buffered_direct() < BUDGET,
                    };
                    let now = self.now;
                    let Some((wire, _)) = self.side(i).poll(now, room).unwrap() else { break };
                    let msg = match wire {
                        Wire::Relay(Frame::Data { payload, .. }) => {
                            self.relay_out[i] += payload.len();
                            Msg::Relay(payload)
                        }
                        Wire::Relay(_) => continue,
                        Wire::Direct(m) => Msg::Direct(m),
                    };
                    if i == 0 {
                        self.up.put(msg);
                    } else {
                        self.down.put(msg);
                    }
                }
            }
        }

        /// Move the clock by `for_ms`, `each` run every step before the
        /// sides' timers: the link carries, both sides read, tick and send.
        fn run(&mut self, for_ms: u64, mut each: impl FnMut(&mut Sim)) {
            let until = self.now + for_ms * 1000;
            while self.now < until {
                self.now += STEP_US;
                let now = self.now;
                self.down.step(now);
                self.up.step(now);
                for (to, msg) in self
                    .down
                    .due(now)
                    .into_iter()
                    .map(|m| (0, m))
                    .chain(self.up.due(now).into_iter().map(|m| (1, m)))
                {
                    let events = match msg {
                        Msg::Relay(payload) => {
                            self.relay_out[1 - to] -= payload.len();
                            self.side(to).receive_relay(&payload, now).unwrap()
                        }
                        Msg::Direct(m) => self.side(to).receive_direct(&m, now).unwrap(),
                    };
                    self.take(to, events);
                }
                each(self);
                for i in 0..2 {
                    self.side(i).tick(now);
                    for e in self.side(i).take_events() {
                        if let PathEvent::DirectDown { remote, why, .. } = e {
                            self.downs.push(Down {
                                side: i,
                                at_us: now,
                                remote,
                                why,
                            });
                        }
                    }
                }
                self.pump();
            }
        }

        fn first_down(&self, side: usize) -> &Down {
            self.downs.iter().find(|d| d.side == side).expect("a side let the direct path go")
        }

        fn kept(&self, what: &str) {
            assert!(self.downs.is_empty(), "{what}: nobody gave the direct path up");
            for s in [&self.a, &self.b] {
                let st = s.stats();
                assert!(st.direct, "{what}: still direct");
                assert_eq!((st.downs, st.lanes.resent), (0, 0), "{what}: nothing given up, nothing sent twice");
            }
        }
    }

    /// Attached, idle for three seconds: the direct round trip measured on an idle path.
    fn idle_direct() -> Sim {
        let mut s = Sim::new(MBIT);
        s.attach();
        s.run(3_000, |_| {});
        let rtt = s.a.stats().direct_rtt_ms.expect("measured");
        assert!(rtt < 100.0, "measured idle: {rtt} ms");
        s
    }

    /// The agent answers three streams the device opened with `bytes` in
    /// all; the device opens a terminal to type into (the sid returned).
    fn transfer(s: &mut Sim, bytes: usize) -> u32 {
        let feeds: Vec<u32> = (0..STREAMS)
            .map(|k| s.a.mux().open(StreamClass::Rpc, format!("GET /h/{k}").as_bytes()).unwrap())
            .collect();
        let term = s.a.mux().open(StreamClass::Term, b"t-1").unwrap();
        s.pump();
        s.run(200, |_| {});
        for sid in feeds {
            s.b.mux().send(sid, &vec![7u8; bytes / STREAMS]).unwrap();
        }
        term
    }

    /// A keystroke every 500 ms into `term`.
    fn typing(term: u32) -> impl FnMut(&mut Sim) {
        move |s: &mut Sim| {
            if s.now.is_multiple_of(500_000) {
                s.a.mux().send(term, b"k").unwrap();
            }
        }
    }

    const BYTES: usize = 600 * 1024;

    #[test]
    fn six_hundred_kb_on_a_shared_one_megabit_path_is_kept_though_acknowledgements_come_seconds_apart() {
        let mut s = idle_direct();
        let term = transfer(&mut s, BYTES);
        // Other traffic takes two thirds of the downlink: each 64 KiB
        // message takes about 1.6 s, longer than UNACKED_TIMEOUT_MS.
        s.down.bytes_per_ms = MBIT / 3.0;
        let (mut gap_us, mut last_got, mut last_at) = (0u64, 0usize, s.now);
        let mut keys = typing(term);
        s.run(25_000, |s| {
            keys(s);
            if s.got[0] != last_got {
                gap_us = gap_us.max(s.now - last_at);
                last_got = s.got[0];
                last_at = s.now;
            }
        });
        s.kept("shared");
        assert_eq!(s.got[0], BYTES, "all of it, over the direct path");
        assert!(gap_us > UNACKED_TIMEOUT_MS * 1000, "data came as much as {gap_us} µs apart");
    }

    #[test]
    fn six_hundred_kb_on_a_one_megabit_path_that_stalls_for_two_seconds_is_kept() {
        let mut s = idle_direct();
        let term = transfer(&mut s, BYTES);
        let stall_at = s.now + 1_500_000;
        let mut keys = typing(term);
        s.run(15_000, |s| {
            s.down.stalled = s.now >= stall_at && s.now < stall_at + 2_000_000;
            keys(s);
        });
        s.kept("stalled");
        assert_eq!(s.got[0], BYTES);
    }

    #[test]
    fn right_after_a_switch_the_direct_paths_frames_wait_behind_the_hub_backlog_and_the_path_is_kept() {
        let mut s = Sim::new(MBIT);
        let feeds: Vec<u32> = (0..STREAMS)
            .map(|k| s.a.mux().open(StreamClass::Rpc, format!("GET /h/{k}").as_bytes()).unwrap())
            .collect();
        let term = s.a.mux().open(StreamClass::Term, b"t-1").unwrap();
        s.pump();
        s.run(500, |_| {});
        // The agent's answers go over the hub path until the direct path
        // comes up: a whole hub window of them on the link.
        for sid in feeds {
            s.b.mux().send(sid, &vec![7u8; BYTES / STREAMS]).unwrap();
        }
        s.pump();
        s.run(100, |_| {});
        s.attach();
        s.run(15_000, typing(term));
        s.kept("switch");
        assert_eq!(s.got[0], BYTES);
    }

    #[test]
    fn a_path_that_carries_nothing_much_is_given_up_on_the_floors() {
        // Idle: only probes.
        let mut s = idle_direct();
        s.down.kill_direct();
        s.up.kill_direct();
        let died = s.now;
        s.run(6_000, |_| {});
        for side in 0..2 {
            let d = s.first_down(side);
            assert!(!d.remote && d.why.contains("nothing came"), "{side}: {}", d.why);
            assert!(
                d.at_us - died <= (DIRECT_TIMEOUT_MS + 1_000) * 1000 + 2 * STEP_US,
                "{side} after {} µs",
                d.at_us - died
            );
        }
        let t = s.a.last_direct_timeout().unwrap();
        assert_eq!(
            (t.timer, t.deadline.limit_ms),
            (DirectTimer::Silence, DIRECT_TIMEOUT_MS as f64),
            "nothing carried, nothing added"
        );
        // A keystroke on an idle path.
        let mut s = idle_direct();
        s.down.kill_direct();
        s.up.kill_direct();
        let term = s.a.mux().open(StreamClass::Term, b"t-1").unwrap();
        s.a.mux().send(term, b"k").unwrap();
        let sent = s.now;
        s.run(3_000, |_| {});
        let d = s.first_down(0);
        assert!(d.why.contains("unacknowledged"), "{}", d.why);
        assert!(d.at_us - sent <= UNACKED_TIMEOUT_MS * 1000 + 2 * STEP_US, "after {} µs", d.at_us - sent);
        let t = s.a.last_direct_timeout().unwrap();
        assert!(
            t.deadline.limit_ms < UNACKED_TIMEOUT_MS as f64 + 10.0,
            "a keystroke adds next to nothing: {t:?}"
        );
    }

    #[test]
    fn a_path_that_dies_under_load_is_given_up_within_the_cap_and_what_it_did_not_deliver_comes_over_the_hub() {
        let mut s = idle_direct();
        let term = transfer(&mut s, BYTES);
        s.run(2_000, typing(term));
        assert!(s.got[0] > 0 && s.got[0] < BYTES, "mid-transfer");
        s.down.kill_direct();
        s.up.kill_direct();
        let died = s.now;
        s.run(30_000, typing(term));
        // The agent, sending, knows soonest: the device's acknowledgements and probes stopped.
        let agent = s.first_down(1);
        assert!(!agent.remote && agent.why.contains("nothing came"), "{}", agent.why);
        assert!(
            agent.at_us - died <= (DIRECT_TIMEOUT_MS + 1_000) * 1000 + 2 * STEP_US,
            "the agent after {} µs",
            agent.at_us - died
        );
        let device = s.first_down(0);
        assert!(
            device.at_us - died <= DIRECT_TIMEOUT_MAX_MS * 1000 + 2 * STEP_US,
            "the device after {} µs",
            device.at_us - died
        );
        assert_eq!(s.got[0], BYTES, "all of it, once");
        assert!(!s.a.direct_active() && !s.b.direct_active());
    }

    #[test]
    fn a_downlink_that_stalls_for_good_under_load_is_given_up_within_the_cap_by_both_sides() {
        let mut s = idle_direct();
        let term = transfer(&mut s, BYTES);
        s.run(2_000, typing(term));
        assert!(s.got[0] > 0 && s.got[0] < BYTES, "mid-transfer");
        s.down.stalled = true;
        let stuck = s.now;
        s.run(DIRECT_TIMEOUT_MAX_MS + 1_000, typing(term));
        let device = s.first_down(0);
        assert!(!device.remote && device.why.contains("nothing came"), "{}", device.why);
        for side in 0..2 {
            let d = s.first_down(side);
            assert!(
                d.at_us - stuck <= DIRECT_TIMEOUT_MAX_MS * 1000 + 2 * STEP_US,
                "{side} after {} µs",
                d.at_us - stuck
            );
        }
        s.down.stalled = false;
        s.run(30_000, typing(term));
        assert_eq!(s.got[0], BYTES, "all of it, once, in the end");
    }
}
