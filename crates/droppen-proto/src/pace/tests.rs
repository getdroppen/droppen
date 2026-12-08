use super::*;

const MS: u64 = 1000;

/// A sender with endless bulk (16 KiB chunks) on a path that drains `rate`
/// bytes a millisecond into a deep queue, a marker answered `rtt` ms after
/// what is ahead of it has drained. The link can change under it; its
/// clock and what is in flight carry on.
struct Sim {
    now: u64,
    rate: u64,
    rtt: u64,
    queue: VecDeque<(u64, Option<u64>)>,
    answers: VecDeque<(u64, u64)>,
    nonce: u64,
    credit: u64,
    /// Delivered over the last `run`, and whether it drained or deferred during it.
    delivered: u64,
    drained: bool,
    deferred: bool,
    /// The peer's traffic this way: bytes a ms, a probe in every so many
    /// (0: none), and how long its queue holds the answers back (ms).
    rx: u64,
    probe_every: u64,
    back: u64,
    unprobed: u64,
    /// Out of data: nothing more to send.
    stop: bool,
}

impl Sim {
    fn new(rate: u64, rtt: u64) -> Self {
        Self {
            now: 0,
            rate,
            rtt,
            queue: VecDeque::new(),
            answers: VecDeque::new(),
            nonce: 0,
            credit: 0,
            delivered: 0,
            drained: false,
            deferred: false,
            rx: 0,
            probe_every: 0,
            back: 0,
            unprobed: 0,
            stop: false,
        }
    }

    fn mark(&mut self, pace: &mut Pace) {
        self.nonce += 1;
        pace.marker_sent(self.nonce, self.now * MS);
        self.queue.push_back((0, Some(self.nonce)));
    }

    fn run(&mut self, pace: &mut Pace, ms: u64) -> &mut Self {
        self.delivered = 0;
        self.drained = false;
        self.deferred = false;
        for _ in 0..ms {
            if self.rx > 0 {
                pace.received(self.rx as usize);
                self.unprobed += self.rx;
                if self.probe_every > 0 && self.unprobed >= self.probe_every {
                    pace.peer_probe();
                    self.unprobed = 0;
                }
            }
            while self.answers.front().is_some_and(|&(at, _)| at <= self.now) {
                let (_, n) = self.answers.pop_front().unwrap();
                pace.answered(n, self.now * MS);
            }
            if self.stop && pace.stopped(false, true) {
                self.mark(pace);
            }
            while !self.stop {
                match pace.next(self.now * MS) {
                    Next::Marker => self.mark(pace),
                    Next::Data(b) if b.bulk >= crate::mux::MIN_CUT => {
                        let n = (b.bulk as u64).min(16 * 1024);
                        pace.data_sent(n as usize, self.now * MS);
                        self.queue.push_back((n, None));
                    }
                    Next::Data(_) => {
                        if pace.stopped(true, false) {
                            self.mark(pace);
                        }
                        break;
                    }
                }
            }
            self.drained |= pace.stats().draining;
            self.deferred |= pace.stats().deferring;
            self.credit += self.rate;
            while let Some(&(bytes, marker)) = self.queue.front() {
                if bytes > self.credit {
                    self.queue.front_mut().unwrap().0 -= self.credit;
                    self.delivered += self.credit;
                    self.credit = 0;
                    break;
                }
                self.credit -= bytes;
                self.delivered += bytes;
                self.queue.pop_front();
                if let Some(n) = marker {
                    self.answers.push_back((self.now + self.rtt + self.back, n));
                }
            }
            if self.queue.is_empty() {
                self.credit = 0;
            }
            self.now += 1;
        }
        self
    }

    /// What waits in the queue, in ms of the link.
    fn queued_ms(&self) -> u64 {
        self.queue.iter().map(|(b, _)| b).sum::<u64>() / self.rate
    }
}

#[test]
fn a_slow_path_is_held_near_the_floor_and_kept_busy() {
    // 1 Mbps (125 bytes a ms), 70 ms: the product is 9 KB.
    let mut pace = Pace::new(512 * 1024);
    let mut sim = Sim::new(125, 70);
    let delivered = sim.run(&mut pace, 20_000).delivered;
    let s = pace.stats();
    assert_eq!(s.cap, FLOOR, "{s:?}");
    assert!(!s.startup, "a flat rate ends startup: {s:?}");
    assert!(pace.inflight() <= FLOOR, "{s:?}");
    assert!(sim.queued_ms() <= 550, "{}", sim.queued_ms());
    // The link was kept busy: within 3% of 20 s at 1 Mbps, drains included.
    assert!(delivered as f64 >= 0.97 * 125.0 * 20_000.0, "{delivered}");
    let rate = s.rate.unwrap();
    assert!((110_000.0..=140_000.0).contains(&rate), "{rate}");
    let rtt = s.min_rtt_ms.unwrap();
    assert!((70.0..=110.0).contains(&rtt), "a clean round trip, not the queue's: {rtt}");
}

#[test]
fn a_fast_path_grows_to_twice_its_product_within_a_few_round_trips() {
    // 50 Mbps (6250 bytes a ms), 20 ms: the product is 125 KB.
    let mut pace = Pace::new(512 * 1024);
    let mut sim = Sim::new(6250, 20);
    // Within the first 100 ms (five round trips) the link is busy most of the time…
    let early = sim.run(&mut pace, 100).delivered;
    assert!(early as f64 >= 0.75 * 6250.0 * 100.0, "{early} {:?}", pace.stats());
    // …and after it all of it, with twice the product in flight.
    let later = sim.run(&mut pace, 1_900).delivered;
    assert!(later as f64 >= 0.99 * 6250.0 * 1900.0, "{later}");
    let s = pace.stats();
    assert!(!s.startup && s.cap >= 230_000 && s.cap <= 330_000, "{s:?}");
    // The ceiling holds whatever the product: 50 Mbps at 200 ms is 1.25 MB.
    let mut pace = Pace::new(512 * 1024);
    Sim::new(6250, 200).run(&mut pace, 4_000);
    assert_eq!(pace.cap(), 512 * 1024);
}

#[test]
fn a_path_that_slows_down_brings_its_cap_down_within_a_couple_of_seconds() {
    let mut pace = Pace::new(512 * 1024);
    let mut sim = Sim::new(6250, 20);
    sim.run(&mut pace, 2_000);
    assert!(pace.cap() > 200_000);
    // The same path, now 1 Mbps: what it had queued drains, the cap falls to the floor.
    sim.rate = 125;
    sim.run(&mut pace, 4_000);
    assert_eq!(pace.cap(), FLOOR, "{:?}", pace.stats());
    assert!(sim.queued_ms() <= 550, "{}", sim.queued_ms());
    // And back: it grows again within a second.
    sim.rate = 6250;
    let back = sim.run(&mut pace, 1_000).delivered;
    assert!(back as f64 >= 0.9 * 6250.0 * 1000.0, "{back} {:?}", pace.stats());
}

#[test]
fn interactive_data_has_headroom_bulk_has_none_and_control_needs_no_budget() {
    let mut pace = Pace::new(512 * 1024);
    assert_eq!(pace.next(0), Next::Marker, "the first flight is timed first");
    pace.marker_sent(1, 0);
    pace.data_sent((FLOOR - OVERHEAD) as usize, 0);
    assert_eq!(pace.next(0), Next::Marker, "a spacing marker is due");
    pace.marker_sent(2, 0);
    assert_eq!(
        pace.next(0),
        Next::Data(Budget {
            interactive: HEADROOM as usize,
            bulk: 0
        })
    );
    assert!(!pace.stopped(true, false), "nothing unmarked");
    // The answers bring the room back.
    assert!(pace.answered(2, 70 * MS));
    assert_eq!(pace.inflight(), 0);
    assert!(!pace.answered(1, 70 * MS), "covered by the later one");
    assert!(!pace.answered(99, 70 * MS), "not a marker of this path");
}

#[test]
fn a_small_tail_needs_no_marker_and_counts_as_delivered_after_a_quiet_round_trip() {
    let mut pace = Pace::new(512 * 1024);
    assert_eq!(pace.next(0), Next::Marker);
    pace.marker_sent(1, 0);
    pace.answered(1, 50 * MS);
    // A keystroke's echo, then nothing.
    pace.data_sent(60, 60 * MS);
    assert!(!pace.stopped(false, true), "too small to mark");
    assert_eq!(pace.inflight(), 60);
    // Not yet a round trip later: still out.
    let _ = pace.next(100 * MS);
    assert_eq!(pace.inflight(), 60);
    // The next one, a quiet round trip later, finds it delivered.
    let _ = pace.next(200 * MS);
    assert_eq!(pace.inflight(), 0);
    // A bigger tail is marked when the sender runs out.
    pace.data_sent(5000, 200 * MS);
    assert!(pace.stopped(false, true));
}

#[test]
fn a_path_busy_past_the_window_is_drained_for_a_clean_round_trip() {
    let mut pace = Pace::new(512 * 1024);
    let mut sim = Sim::new(125, 70);
    assert!(!sim.run(&mut pace, 9_000).drained);
    let rtt = pace.stats().min_rtt_ms.unwrap();
    // Kept busy past the window, it drains once, and the minimum is fresh after.
    let before = pace.min_rtt.unwrap().1;
    assert!(sim.run(&mut pace, 3_000).drained, "{:?}", pace.stats());
    let (fresh, at) = pace.min_rtt.unwrap();
    assert!(at > before, "refreshed");
    assert!((fresh as f64 / 1000.0) <= rtt + 40.0, "{rtt} → {fresh} µs");
    // Draining cost the link about a round trip: 1 Mbps for 3 s, less a little.
    assert!(sim.delivered as f64 >= 0.95 * 125.0 * 3_000.0, "{}", sim.delivered);
    assert!(!sim.run(&mut pace, 5_000).drained, "not again so soon");
}

/// A drain ends with a few KiB still out (BBR keeps a few packets too):
/// waiting for nothing at all to be out held everything for as long as
/// small writes kept coming faster than one a round trip.
#[test]
fn a_drain_ends_with_a_small_tail_still_out() {
    let mut pace = Pace::new(512 * 1024);
    assert_eq!(pace.next(0), Next::Marker);
    pace.marker_sent(1, 0);
    pace.answered(1, 70 * MS);
    pace.data_sent(60_000, 100 * MS);
    pace.marker_sent(2, 100 * MS);
    pace.data_sent(2_000, 150 * MS);
    // Busy past the window with no clean marker: drained, and the tail marked.
    assert_eq!(pace.next(10_200 * MS), Next::Data(Budget::NONE));
    assert!(pace.stats().draining);
    assert!(pace.stopped(true, false));
    pace.marker_sent(3, 10_200 * MS);
    // What came before the tail is delivered: 2000 bytes still out, and the drain is over.
    assert!(pace.answered(2, 10_300 * MS));
    assert_eq!(pace.inflight(), 2_000);
    assert_eq!(pace.next(10_300 * MS), Next::Marker, "a clean marker, now");
    assert!(!pace.stats().draining);
    pace.marker_sent(4, 10_300 * MS);
    assert!(matches!(pace.next(10_300 * MS), Next::Data(b) if b.bulk > 0), "and data behind it");
}

#[test]
fn a_seeded_path_starts_from_the_other_paths_rate_and_measures_its_own_round_trip() {
    let mut relay = Pace::new(512 * 1024);
    Sim::new(6250, 20).run(&mut relay, 2_000);
    let (_, rate) = relay.rate_sample().unwrap();
    let mut direct = Pace::seeded(4 << 20, relay.rate_sample());
    assert_eq!(direct.cap(), FLOOR, "no round trip of its own yet");
    assert_eq!(direct.next(3_000 * MS), Next::Marker);
    direct.marker_sent(1, 3_000 * MS);
    direct.answered(1, 3_005 * MS);
    // The relay's 50 Mbps at its own 5 ms, started up.
    assert_eq!(direct.cap(), ((STARTUP_GAIN * rate * 5.0 / 1e3) as u64).max(FLOOR));
    let mut lan = Pace::seeded(4 << 20, Some((0, 50e6)));
    lan.marker_sent(1, 0);
    lan.answered(1, 10 * MS);
    assert_eq!(lan.cap(), (STARTUP_GAIN * 500_000.0) as u64);
    // A path with its own rate keeps it.
    let mut own = relay.clone();
    let before = own.rate_sample();
    own.seed_rate(Some((0, 1.0)));
    assert_eq!(own.rate_sample(), before);
}

#[test]
fn the_shared_scenario_covers_a_drain_startup_a_quiet_tail_and_both_ways() {
    let ops = pace_scenario();
    // The stats: cap inflight rate rtt markers draining startup deferring.
    let field = |op: &String, back: usize| op.split(' ').nth_back(back).unwrap().to_string();
    let flag = |op: &String, back: usize| field(op, back) == "1";
    assert!(ops.iter().any(|op| flag(op, 2)), "a drain");
    let started = ops.iter().position(|op| flag(op, 1)).unwrap();
    assert!(ops[started..].iter().any(|op| !flag(op, 1)), "startup ends");
    assert!(ops.iter().any(|op| op.starts_with("next ") && op.contains("= M")), "markers");
    assert!(ops.iter().any(|op| op.starts_with("stop 1 0 = 1")), "a tail marked when held");
    // The keystroke counts as delivered: nothing in flight the next time.
    let key = ops.iter().position(|op| op.starts_with("data 60 ")).unwrap();
    assert_eq!(field(&ops[key + 2], 6), "0", "{}", ops[key + 2]);
    // A pacing peer's bulk this way: no deferring; an older one's: the cap defers, the window's.
    let probes = ops.iter().position(|op| op.starts_with("probe")).unwrap();
    let deferred = ops.iter().position(|op| flag(op, 0)).unwrap();
    assert!(deferred > probes && !ops[probes..deferred].iter().any(|op| op.starts_with("probe ") && flag(op, 0)));
    assert_eq!(field(&ops[deferred], 7), (512 * 1024).to_string(), "{}", ops[deferred]);
    assert!(!flag(ops.last().unwrap(), 0), "and not once the peer is quiet");
    assert!(ops.len() < 6_000, "{}", ops.len());
}

/// Both ways at once, with a pacing peer: its queue holds the answers back
/// a little — its share of two floors less a round trip, about 0.2 s at
/// 1 Mbps (`link_sim` runs the two ends for real) — which neither refreshes
/// the minimum (it would take the peer's queue in and grow the cap from
/// it) nor starts a drain; the cap stays this side's own and the link
/// stays busy.
#[test]
fn an_answer_path_loaded_by_a_pacing_peer_changes_nothing_but_drains() {
    let mut pace = Pace::new(512 * 1024);
    let mut sim = Sim::new(125, 70);
    sim.run(&mut pace, 1_000);
    sim.rx = 125;
    sim.probe_every = 16 * 1024;
    sim.back = 220;
    let run = sim.run(&mut pace, 30_000);
    assert!(!run.drained && !run.deferred, "{:?}", pace.stats());
    let delivered = run.delivered;
    assert!(delivered as f64 >= 0.95 * 125.0 * 30_000.0, "{delivered}");
    let s = pace.stats();
    assert_eq!(s.cap, FLOOR + LOADED_SLACK, "its own, and the slack two ends sending share");
    assert!(s.min_rtt_ms.unwrap() < 110.0, "the path's own round trip, not the peer's queue: {s:?}");
}

/// The peer's trickle (a terminal's output, 40 KB/s against a 20 Mbps
/// upload) is not a load on the answer path: when the round trip goes
/// from 20 to 200 ms, the minimum follows, and the cap with it.
#[test]
fn a_trickle_from_the_peer_does_not_freeze_the_minimum() {
    let mut pace = Pace::new(512 * 1024);
    let mut sim = Sim::new(2500, 20);
    sim.run(&mut pace, 5_000);
    sim.rtt = 200;
    sim.rx = 40;
    sim.probe_every = 16 * 1024;
    sim.run(&mut pace, 15_000);
    let s = pace.stats();
    assert!(s.min_rtt_ms.unwrap() >= 150.0, "{s:?}");
    let tail = sim.run(&mut pace, 5_000).delivered;
    assert!(tail as f64 >= 0.9 * 2500.0 * 5_000.0, "{tail} {:?}", pace.stats());
}

/// A clean marker whose answer did come back behind the peer's bulk, once
/// the minimum is due: the minimum is taken from it, less what the peer
/// can have had queued ahead of the answer (its floor, at the path's rate).
#[test]
fn an_overdue_minimum_is_refreshed_from_a_loaded_clean_marker_less_the_peers_queue() {
    let mut pace = Pace::new(512 * 1024);
    let mut sim = Sim::new(2500, 20);
    sim.run(&mut pace, 2_000);
    let min = pace.min_rtt.unwrap();
    // Out of data, then quiet a while; then a flight again, its lead marker clean.
    sim.stop = true;
    sim.run(&mut pace, 1_000);
    assert_eq!(pace.inflight(), 0);
    let t = (sim.now + 6_000) * MS;
    assert_eq!(pace.next(t), Next::Marker);
    pace.marker_sent(99, t);
    pace.received(500_000);
    assert!(pace.answered(99, t + 300 * MS));
    let (rtt, at) = pace.min_rtt.unwrap();
    assert!(at > min.1 && rtt < 300_000, "refreshed, less the wait: {rtt} µs");
    let peak = pace.peak.max().unwrap().1;
    let wait_ms = FLOOR as f64 * 1e3 / peak.max(500_000.0 * 1e3 / 300.0);
    assert_eq!(rtt, (300.0 - wait_ms).floor() as u64 * 1000);
}

/// A pacing sender's small writes, each counted as delivered before the
/// next (3 KB every 100 ms on a 70 ms path), are still marked every
/// 16 KiB: a peer never sees more of its data than that without a probe.
#[test]
fn small_writes_are_marked_every_sixteen_kib_even_when_each_folds() {
    let mut pace = Pace::new(512 * 1024);
    assert_eq!(pace.next(0), Next::Marker);
    pace.marker_sent(1, 0);
    pace.answered(1, 70 * MS);
    let (mut nonce, mut unprobed, mut most) = (1, 0u64, 0u64);
    for k in 1..=100u64 {
        let t = k * 100 * MS;
        if pace.next(t) == Next::Marker {
            nonce += 1;
            pace.marker_sent(nonce, t);
            pace.answered(nonce, t + 70 * MS);
            unprobed = 0;
        }
        pace.data_sent(3_000, t);
        unprobed += 3_000;
        most = most.max(unprobed);
        assert!(!pace.stopped(false, true), "a 3 KB tail is not marked as it goes");
    }
    assert!(most <= MIN_SPACING + 3_000, "{most}");
    assert!(nonce >= 15, "{nonce}");
}

/// Both ways at once, with an older peer: its whole window holds the
/// answers back seconds, and no cap below the window keeps the link busy.
/// Its bulk carries no marker; the cap defers to the window while it
/// lasts, and comes back when the peer is quiet.
#[test]
fn an_older_peers_unmarked_bulk_makes_the_cap_defer_to_the_window() {
    let mut pace = Pace::new(512 * 1024);
    let mut sim = Sim::new(125, 70);
    sim.run(&mut pace, 1_000);
    sim.rx = 125;
    sim.back = 3_700;
    let run = sim.run(&mut pace, 30_000);
    assert!(run.deferred);
    let delivered = run.delivered;
    assert!(delivered as f64 >= 0.85 * 125.0 * 30_000.0, "{delivered} {:?}", pace.stats());
    assert_eq!(pace.cap(), 512 * 1024);
    // The same peer probing once a second (an older page's direct path): still unmarked bulk.
    let mut again = Pace::new(512 * 1024);
    let mut sim = Sim::new(125, 70);
    sim.run(&mut again, 1_000);
    sim.rx = 125;
    sim.probe_every = 125 * 1000;
    sim.back = 3_700;
    assert!(sim.run(&mut again, 20_000).deferred);
    // Quiet again: back to its own cap.
    sim.rx = 0;
    sim.back = 0;
    sim.run(&mut again, 10_000);
    assert_eq!(again.cap(), FLOOR, "{:?}", again.stats());
}
