//! What a sender keeps in flight on one path: about what that path carries in
//! a round trip, not the whole window its receiver allows.
//!
//! The hub window ([`crate::flow::INITIAL_CREDIT`], 512 KiB a direction) and a
//! direct path's limit ([`crate::path::UNACKED_LIMIT`]) are what a receiver
//! lets a sender have outstanding. On a 1 Mbps link 512 KiB is four seconds of
//! queue in the sockets, the relay and the DataChannel between the two ends,
//! and whatever is sent after it — an rpc response, a probe's answer — waits
//! that long behind it. [`Pace`] is the sender's own bound below those, purely
//! local: nothing on the wire changes, and a receiver of any version that
//! speaks paths works with it.
//!
//! ```text
//! cap = clamp(GAIN × rate × min_rtt, FLOOR, ceiling)
//! ```
//!
//! where `rate` is the delivery rate the path has shown and `min_rtt` the
//! shortest round trip it has taken lately, both measured here; `ceiling` is
//! the limit the receiver already sets (the hub window, or the direct path's).
//!
//! # Markers
//!
//! The sender follows its data with *markers*: [`crate::path::Envelope::Probe`]s
//! numbered from the session's probe nonces, which every receiver that speaks
//! [`crate::path::CLIENT_FEATURE`] answers at once on the path they came by,
//! old ones included. A path delivers in order, so a marker's answer says the
//! receiver has read everything sent before the marker on that path — as an
//! acknowledgement says it for TCP. From the answers:
//!
//! - **in flight**: data sent on the path less what an answered marker covers;
//! - **delivery rate**, sample by sample as BBR takes it: what was delivered
//!   between the delivery last heard of when a marker left and that marker's
//!   answer, over the longer of the time it took to send and to deliver. While
//!   the sender ran out of data (app-limited) a sample counts only when it is
//!   higher than the estimate. The rate is the highest sample of the last
//!   [`RATE_WINDOW_US`], so it grows back as fast as the path allows and falls
//!   within a second when the path slows;
//! - **minimum round trip**: a marker's own (sent to answered). A marker with
//!   data queued ahead of it times the queue too, so a sample only ever lowers
//!   the minimum; it is refreshed — taken anew even when higher — only from a
//!   *clean* marker, one with no more than [`SMALL`] ahead of it, at most every
//!   [`MIN_RTT_REFRESH_US`]. Taken from a queue, the minimum would feed itself:
//!   a bigger cap, a longer queue, a longer round trip, a bigger cap. A path
//!   kept busy for [`MIN_RTT_WINDOW_US`] without a clean marker is *drained*:
//!   no new data until no more than [`SMALL`] is out, then a clean marker and
//!   data again behind it (BBR's ProbeRTT, which keeps a few packets out too:
//!   about a round trip of idle link every ten seconds).
//!
//! # Both ways at once
//!
//! A marker's answer comes back behind whatever the peer is sending this way,
//! and from round trips, rates and what is in flight alone that wait cannot be
//! told from this side's own queue (in flight is rate × round trip either
//! way). What this side *receives* tells:
//!
//! - more than [`QUIET_RX`] during a marker's round trip, and more than
//!   [`LOADED_SHARE`] of what the path carries in it (a terminal's output is a
//!   trickle), and the answer path was **loaded**. Such a round trip never refreshes the minimum, which
//!   would take in the peer's queue and grow the cap from it (and a drain does
//!   not start for one: it could not measure it); it may lower it, and on a
//!   path loaded from its first marker on it seeds it — or refreshes it, a
//!   clean marker's once the minimum is due — less what the peer can have had
//!   queued ahead of the answer (what came in, a pacing peer's [`FLOOR`] at
//!   most, at the rate the path or the peer's traffic came).
//! - A peer that paces marks its data at least every quarter of its cap; the
//!   older ones probe once a second on a direct path and once in five seconds
//!   on the hub path. Bulk from a peer that does not mark it is an older
//!   peer's: its whole window is queued in front of this side's answers, and
//!   no cap below that window keeps this side's link busy. While it lasts the
//!   cap **defers** to the window, as both ends did before; it costs little
//!   that peer's queue did not already cost.
//!
//! Two pacing ends share their queues: what both keep queued comes to about
//! a cap less a round trip, and how it splits between the two directions is
//! nobody's to say. Each end's answers come out from behind the other's data
//! in bursts (two-way traffic's acknowledgement compression), and a link
//! idles when its share runs out. So while the answers come back loaded the
//! cap is [`LOADED_SLACK`] more and markers go every sixteenth of it
//! ([`LOADED_SPACING`] at least) rather than every quarter: within a tenth of
//! what both directions carry unpaced, for a few hundred milliseconds more
//! of queue at 1 Mbps. (Sending at a paced rate rather than in bursts would
//! do better; it needs timers in both drivers.)
//!
//! What counts is stream data (and what a fallback resends). The
//! multiplexer's own frames — opens, credits, closes — never wait for the cap
//! and are not counted against it: a side that mostly reads sends a steady
//! trickle of credits, which would otherwise keep its count from ever falling
//! back to nothing.
//!
//! Markers go **before** the first data of a flight when the minimum is due a
//! refresh (or unknown), **every** quarter of the cap and never closer than
//! [`MIN_SPACING`], and **after** the last data when sending stops: held by the
//! cap, or out of data with more than [`SMALL`] unmarked. A few keystrokes'
//! worth is not followed by a probe each time; it counts as delivered once the
//! path has been quiet for a round trip — but never more than [`MIN_SPACING`]
//! of data goes unmarked, so a peer that paces is never taken for an older one.
//!
//! # Under the cap
//!
//! New data goes by [`Budget`]: term, rpc and mux frames may go [`HEADROOM`]
//! past the cap, blob frames only up to it, so a small answer never waits for
//! a bulk frame to be delivered first — only behind what is already on the
//! wire, which the cap keeps short. A frame bigger than what is left is cut to
//! fit ([`crate::mux::Mux::poll_within`]). Control frames (the multiplexer's
//! own, probes and their answers, acknowledgements, the hub's credits) never
//! wait for the cap.
//!
//! # The numbers
//!
//! - [`FLOOR`] 64 KiB: a whole frame ([`crate::frame::MAX_PAYLOAD_LEN`]) always
//!   fits; at 1 Mbps it is half a second of queue, the most the cap adds where
//!   the product is smaller (1 Mbps × 70 ms is 9 KB).
//! - [`GAIN`] 2: twice the product keeps the link busy while room comes back
//!   in steps (a marker's spacing, a quarter of the cap) a round trip late, and
//!   adds about one more round trip of queue. BBR's window gain is 2 for the
//!   same reasons.
//! - Until a path has a rate and a round trip, its cap is the floor. A new
//!   path then grows with [`STARTUP_GAIN`] (BBR's 2/ln 2) until three rounds
//!   in a row bring less than a quarter more rate, and with [`GAIN`] after:
//!   from the floor it reaches 50 Mbps × 20 ms in about two round trips. A
//!   round counts unless the sender ran out of data in it; one held by the
//!   peer's stream window counts.
//! - [`QUIET_RX`] 8 KiB: an answer path carrying the peer's bulk brings at
//!   least a round trip of it (9 KB at 1 Mbps, 70 ms), a quiet one a few
//!   control frames. [`UNMARKED_SPANS`] 4: the peer's bulk counts as unmarked
//!   past four times the spacing a pacing peer at its rate would keep — 64 KiB
//!   at 1 Mbps, against an older peer's 125 KB a second at the least.
//!
//! Times are microseconds of the session's clock; the browser's half
//! (`web/src/lib/e2e/pace.ts`) keeps milliseconds, with the same rules, held
//! to the same numbers by a shared vector (`pace_scenario`, in `vectors/rust.json`).

use std::collections::VecDeque;

use crate::mux::Budget;

/// The least a cap ever is: one whole frame in flight.
pub const FLOOR: u64 = 64 * 1024;
/// The cap is this many times the measured bandwidth-delay product…
pub const GAIN: f64 = 2.0;
/// …and this many while a new path's rate is still growing (BBR's startup gain, 2/ln 2).
pub const STARTUP_GAIN: f64 = 2.885;
/// A round's rate counts as growth when it is this much more than the last that did…
pub const STARTUP_GROWTH: f64 = 1.25;
/// …and startup ends after this many rounds without.
pub const STARTUP_ROUNDS: u32 = 3;
/// How far past the cap term, rpc and mux data may go (blob may not).
pub const HEADROOM: u64 = 16 * 1024;
/// A tail this small needs no marker; a marker with no more than this ahead of it is clean.
pub const SMALL: u64 = 4 * 1024;
/// Markers go every quarter of the cap, never closer than this.
pub const MIN_SPACING: u64 = 16 * 1024;
/// The rate is the highest sample of this long.
pub const RATE_WINDOW_US: u64 = 1_000_000;
/// A clean marker refreshes the minimum round trip once it is this old.
pub const MIN_RTT_REFRESH_US: u64 = 5_000_000;
/// A minimum round trip this old, on a path that has had no clean marker since, drains it for one.
pub const MIN_RTT_WINDOW_US: u64 = 10_000_000;
/// Before a round trip is known, how long a path must be quiet for a small unmarked tail to count as delivered.
pub const QUIET_US: u64 = 250_000;
/// The most markers out at once; past it the oldest is forgotten (a later one covers what it did).
pub const MAX_MARKERS: usize = 64;
/// What sealing adds to a multiplexer frame on its way to the wire (envelope 17, data header 5, tag 16, a DataChannel message's kind 1), rounded up.
pub const OVERHEAD: u64 = 64;
/// More than this received during a marker's round trip — and more than
/// [`LOADED_SHARE`] of what this path carries in it — and its answer came back
/// behind the peer's traffic.
pub const QUIET_RX: u64 = 8 * 1024;
/// The peer's traffic loads the answer path when it comes at more than this
/// share of the rate this path has carried lately: less, and it is a trickle
/// (a terminal's output) that queues nothing in front of the answers.
pub const LOADED_SHARE: f64 = 0.5;
/// The peer's bulk is unmarked (an older peer's) past this many of a pacing peer's marker spacings without a probe.
pub const UNMARKED_SPANS: u64 = 4;
/// While the answers come back loaded, markers go every sixteenth of the cap, never closer than this…
pub const LOADED_SPACING: u64 = 4 * 1024;
/// …and the cap is this much more: two ends both sending share their queues, and each needs some of it.
pub const LOADED_SLACK: u64 = 24 * 1024;

/// What the cap lets go next, given that there is data waiting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// A marker first.
    Marker,
    /// New data, within this budget.
    Data(Budget),
}

/// A path's pace, for logs.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PaceStats {
    /// What may be in flight now (bytes).
    pub cap: u64,
    /// Data sent and not yet known to be delivered (bytes).
    pub inflight: u64,
    /// The delivery rate measured (bytes a second).
    pub rate: Option<f64>,
    /// The minimum round trip measured (ms).
    pub min_rtt_ms: Option<f64>,
    /// Markers out.
    pub markers: usize,
    /// Held for a clean round trip ([`MIN_RTT_WINDOW_US`]).
    pub draining: bool,
    /// Still finding the path's rate ([`STARTUP_GAIN`]).
    pub startup: bool,
    /// Deferring to the window: the peer's bulk is an older peer's ([`UNMARKED_SPANS`]).
    pub deferring: bool,
}

#[derive(Debug, Clone, Copy)]
struct Marker {
    nonce: u64,
    /// `sent` when it left: everything before it.
    offset: u64,
    sent_us: u64,
    /// The delivery state when it left (BBR's `delivered`, `delivered_time`, `first_sent_time`).
    delivered: u64,
    delivered_at_us: u64,
    first_sent_us: u64,
    app_limited: bool,
    clean: bool,
    /// What had been received on the path when it left.
    rx: u64,
}

/// The highest sample of a window: a deque falling in rate, rising in time.
#[derive(Debug, Clone, Default)]
struct MaxFilter {
    samples: VecDeque<(u64, f64)>,
}

impl MaxFilter {
    fn push(&mut self, at_us: u64, rate: f64) {
        self.push_within(at_us, rate, RATE_WINDOW_US);
    }

    fn push_within(&mut self, at_us: u64, rate: f64, window_us: u64) {
        while self.samples.back().is_some_and(|&(_, r)| r <= rate) {
            self.samples.pop_back();
        }
        self.samples.push_back((at_us, rate));
        // The newest always stays: across a quiet spell the last estimate holds.
        while self.samples.len() > 1 && self.samples.front().is_some_and(|&(t, _)| at_us.saturating_sub(t) > window_us) {
            self.samples.pop_front();
        }
    }

    fn max(&self) -> Option<(u64, f64)> {
        self.samples.front().copied()
    }
}

/// One path's in-flight cap and what it measures (module docs).
#[derive(Debug, Clone)]
pub struct Pace {
    ceiling: u64,
    /// Data bytes sent on the path, and how many of them an answered marker covers.
    sent: u64,
    delivered: u64,
    /// Data bytes sent since the last marker.
    unmarked: u64,
    last_data_us: Option<u64>,
    /// When `delivered` last moved, and when the data its sample interval starts with left (BBR).
    delivered_at_us: u64,
    first_sent_us: u64,
    /// While nonzero, samples are app-limited: the sender ran out of data with this much sent.
    app_limited_until: u64,
    markers: VecDeque<Marker>,
    rate: MaxFilter,
    /// The highest rate of the last [`MIN_RTT_WINDOW_US`]: what the path
    /// carries, for telling the peer's bulk from a trickle ([`LOADED_SHARE`]),
    /// even while a stale minimum holds this path's own rate down.
    peak: MaxFilter,
    /// Data sent since the last marker, a folded tail included: a peer that
    /// paces is told so at least every [`MIN_SPACING`].
    since_marker: u64,
    /// The minimum round trip and when it was taken (µs).
    min_rtt: Option<(u64, u64)>,
    draining: bool,
    /// Startup: the rate still grows ([`STARTUP_GAIN`]); the best round's
    /// rate so far and how many rounds since have not beaten it by a quarter.
    startup: bool,
    full_rate: f64,
    flat_rounds: u32,
    /// A round ends when a marker sent with this much delivered is answered.
    next_round: u64,
    /// Bytes received on the path, whether the last answer came back loaded
    /// and the rate the peer's traffic came at then (bytes a second), where
    /// the peer's last probe came, and how far apart its last two came.
    rx: u64,
    loaded: bool,
    rx_rate: f64,
    rx_at_probe: u64,
    probe_gap: u64,
}

impl Pace {
    /// A fresh path's pace under `ceiling` (the receiver's own limit).
    pub fn new(ceiling: usize) -> Self {
        Self {
            ceiling: (ceiling as u64).max(FLOOR),
            sent: 0,
            delivered: 0,
            unmarked: 0,
            last_data_us: None,
            delivered_at_us: 0,
            first_sent_us: 0,
            app_limited_until: 0,
            markers: VecDeque::new(),
            rate: MaxFilter::default(),
            peak: MaxFilter::default(),
            since_marker: 0,
            min_rtt: None,
            draining: false,
            startup: true,
            full_rate: 0.0,
            flat_rounds: 0,
            next_round: 0,
            rx: 0,
            loaded: false,
            rx_rate: 0.0,
            rx_at_probe: 0,
            probe_gap: 0,
        }
    }

    /// A new path's pace that starts from another path's rate (`(when, bytes a
    /// second)`): the bottleneck two paths share is usually the access link
    /// under both. Its own round trip is measured by its first marker; until
    /// then the cap is the floor.
    pub fn seeded(ceiling: usize, rate: Option<(u64, f64)>) -> Self {
        let mut pace = Self::new(ceiling);
        pace.seed_rate(rate);
        pace
    }

    /// Take another path's rate when this one has none of its own.
    pub fn seed_rate(&mut self, rate: Option<(u64, f64)>) {
        if let (None, Some((at, r))) = (self.rate.max(), rate) {
            self.rate.push(at, r);
            self.peak.push_within(at, r, MIN_RTT_WINDOW_US);
        }
    }

    /// The rate estimate and when its sample was taken.
    pub fn rate_sample(&self) -> Option<(u64, f64)> {
        self.rate.max()
    }

    /// Data has gone without a marker for [`MIN_SPACING`] (resends after a
    /// fallback, which go ahead of the pace): one is due before more.
    pub fn marker_due(&self) -> bool {
        self.since_marker >= MIN_SPACING
    }

    pub fn inflight(&self) -> u64 {
        self.sent - self.delivered
    }

    pub fn cap(&self) -> u64 {
        if self.deferring() {
            return self.ceiling;
        }
        let own = self.own_cap();
        if self.answers_loaded() {
            (own + LOADED_SLACK).min(self.ceiling)
        } else {
            own
        }
    }

    /// The cap from what this path measured, deferring aside.
    fn own_cap(&self) -> u64 {
        match (self.rate.max(), self.min_rtt) {
            (Some((_, rate)), Some((rtt_us, _))) => {
                // In milliseconds, as the browser's half has it, so the two round alike.
                let bdp = rate * (rtt_us as f64 / 1e3) / 1e3;
                let gain = if self.startup { STARTUP_GAIN } else { GAIN };
                ((gain * bdp) as u64).clamp(FLOOR, self.ceiling)
            }
            _ => FLOOR,
        }
    }

    /// The last answer came back loaded, or the one still awaited will (as
    /// much came in since it left): an older peer's queue can hold the first
    /// answer back seconds.
    fn answers_loaded(&self) -> bool {
        self.loaded || self.markers.front().is_some_and(|m| self.rx - m.rx > QUIET_RX)
    }

    /// Whether the cap defers to the window: the answers come back loaded,
    /// and the peer's bulk carries no marker where a pacing peer at its rate
    /// would have put several (module docs).
    fn deferring(&self) -> bool {
        if !self.answers_loaded() {
            return false;
        }
        // A pacing peer at the rate its traffic came: its cap, and a marker every quarter of it.
        let rtt_ms = self.min_rtt.map_or(0.0, |(rtt, _)| rtt as f64 / 1e3);
        let peer_cap = ((STARTUP_GAIN * self.rx_rate * rtt_ms / 1e3) as u64).max(FLOOR);
        let spacing = MIN_SPACING.max(peer_cap / 4);
        let unmarked = (self.rx - self.rx_at_probe).max(self.probe_gap);
        unmarked > UNMARKED_SPANS * spacing
    }

    pub fn stats(&self) -> PaceStats {
        PaceStats {
            cap: self.cap(),
            inflight: self.inflight(),
            rate: self.rate.max().map(|(_, r)| r),
            min_rtt_ms: self.min_rtt.map(|(rtt, _)| rtt as f64 / 1000.0),
            markers: self.markers.len(),
            draining: self.draining,
            startup: self.startup,
            deferring: self.deferring(),
        }
    }

    /// With data waiting to go: a marker first, or the data's budget.
    pub fn next(&mut self, now_us: u64) -> Next {
        self.fold(now_us);
        let clean_out = self.markers.iter().any(|m| m.clean);
        if self.inflight() <= SMALL {
            // A new flight, or a drain's end: time the (all but) empty path first when the minimum is due.
            self.draining = false;
            let due = self.min_rtt.is_none_or(|(_, at)| now_us.saturating_sub(at) >= MIN_RTT_REFRESH_US);
            if due && !clean_out {
                return Next::Marker;
            }
        } else if self.draining
            || (!clean_out && !self.loaded && self.min_rtt.is_some_and(|(_, at)| now_us.saturating_sub(at) > MIN_RTT_WINDOW_US))
        {
            // Nothing new until no more than SMALL is out (the tail is marked
            // when the sender finds itself held, [`Pace::stopped`]). Not while
            // the answers come back loaded: no round trip then is the path's own.
            self.draining = true;
            return Next::Data(Budget::NONE);
        }
        // Spaced by the cap this path measured, deferring or not: a peer that
        // paces reads it so. Closer while the answers come back loaded: what
        // is in flight then is about all the round trip needs, and room comes
        // back a spacing late.
        let spacing = if self.answers_loaded() {
            LOADED_SPACING.max(self.own_cap() / 16)
        } else {
            MIN_SPACING.max(self.own_cap() / 4)
        };
        if self.unmarked >= spacing || self.since_marker >= MIN_SPACING {
            return Next::Marker;
        }
        let used = self.inflight() + OVERHEAD;
        let cap = self.cap();
        Next::Data(Budget {
            interactive: (cap + HEADROOM).saturating_sub(used) as usize,
            bulk: cap.saturating_sub(used) as usize,
        })
    }

    /// The path carries new frames again after another did: what this pace
    /// measures next starts out app-limited (its last delivery is old news).
    pub fn resume(&mut self) {
        self.app_limited_until = self.sent.max(1);
    }

    /// `len` bytes came in on the path (anything the peer sent this way).
    pub fn received(&mut self, len: usize) {
        self.rx += len as u64;
    }

    /// A probe of the peer's came in on the path (a marker of a pacing peer's,
    /// or an older one's liveness probe).
    pub fn peer_probe(&mut self) {
        self.probe_gap = self.rx - self.rx_at_probe;
        self.rx_at_probe = self.rx;
    }

    /// `len` bytes of stream data (a sequenced envelope, sealed) left on the path.
    pub fn data_sent(&mut self, len: usize, now_us: u64) {
        if self.inflight() == 0 {
            // A flight starts its own sampling interval (BBR).
            self.delivered_at_us = now_us;
            self.first_sent_us = now_us;
        }
        self.sent += len as u64;
        self.unmarked += len as u64;
        self.since_marker += len as u64;
        self.last_data_us = Some(now_us);
    }

    /// A marker with `nonce` left on the path.
    pub fn marker_sent(&mut self, nonce: u64, now_us: u64) {
        self.markers.push_back(Marker {
            nonce,
            offset: self.sent,
            sent_us: now_us,
            delivered: self.delivered,
            delivered_at_us: self.delivered_at_us,
            first_sent_us: self.first_sent_us,
            app_limited: self.app_limited_until != 0,
            clean: self.inflight() <= SMALL,
            rx: self.rx,
        });
        self.unmarked = 0;
        self.since_marker = 0;
        if self.markers.len() > MAX_MARKERS {
            self.markers.pop_front();
        }
    }

    /// Sending stopped: `held` with data waiting to go (the cap, a drain, the
    /// path's own limit), `idle` with none queued at all (data the peer's
    /// stream window holds back is not idle). Whether a marker should follow
    /// what went.
    pub fn stopped(&mut self, held: bool, idle: bool) -> bool {
        if idle && self.inflight() < self.cap() {
            self.app_limited_until = self.sent.max(1);
        }
        self.unmarked > 0 && (held || self.unmarked > SMALL)
    }

    /// The answer to a probe with `nonce` came on this path: whether it was
    /// one of this pace's markers.
    pub fn answered(&mut self, nonce: u64, now_us: u64) -> bool {
        let Some(i) = self.markers.iter().position(|m| m.nonce == nonce) else {
            return false;
        };
        // Those before it were read before it: its answer covers them.
        let m = self.markers.drain(..=i).next_back().expect("found");
        let rtt_us = now_us.saturating_sub(m.sent_us);
        // What came in meanwhile: the answer path loaded, and at what rate (ms, as the browser's half has it).
        let rx = self.rx - m.rx;
        let rtt_ms = rtt_us as f64 / 1e3;
        let peak = self.peak.max().map_or(0.0, |(_, r)| r);
        // More than a trickle: more than QUIET_RX, and more than half what the path carries in a round trip.
        self.loaded = rx > QUIET_RX.max((LOADED_SHARE * peak * rtt_ms / 1e3) as u64);
        if rtt_us > 0 {
            self.rx_rate = rx as f64 * 1e3 / rtt_ms;
        }
        if !self.loaded {
            self.note_rtt(rtt_us, m.clean, now_us);
        } else if let Some((min, at)) = self.min_rtt {
            // Loaded: the answer waited behind the peer's traffic. The whole
            // round trip may lower the minimum, never refresh it — except a
            // clean marker's, once the minimum is due: less what the peer
            // can have had queued in front of the answer (what came in, a
            // pacing peer's floor at most) at the better of the two rates.
            if rtt_us <= min {
                self.note_rtt(rtt_us, false, now_us);
            } else if m.clean && now_us.saturating_sub(at) >= MIN_RTT_REFRESH_US {
                let wait_ms = rx.min(FLOOR) as f64 * 1e3 / peak.max(self.rx_rate);
                let left_ms = (rtt_ms - wait_ms).floor();
                if left_ms >= 1.0 {
                    self.min_rtt = Some((left_ms as u64 * 1000, now_us));
                }
            }
        } else if self.rx_rate > 0.0 {
            // Loaded from the first marker on: less what a pacing peer keeps
            // queued (its floor, at the rate that traffic came), it seeds the minimum.
            let left_ms = (rtt_us as f64 / 1e3 - FLOOR as f64 * 1e3 / self.rx_rate).floor();
            if left_ms >= 1.0 {
                self.note_rtt(left_ms as u64 * 1000, false, now_us);
            }
        }
        let app_limited = m.app_limited;
        if m.offset > self.delivered {
            self.delivered = m.offset;
            self.delivered_at_us = now_us;
            self.first_sent_us = m.sent_us;
        }
        let data = m.offset - m.delivered;
        let interval = m.sent_us.saturating_sub(m.first_sent_us).max(now_us.saturating_sub(m.delivered_at_us));
        if data > 0 && interval > 0 {
            let rate = data as f64 * 1e6 / interval as f64;
            if !app_limited || self.rate.max().is_none_or(|(_, max)| rate >= max) {
                self.rate.push(now_us, rate);
                self.peak.push_within(now_us, rate, MIN_RTT_WINDOW_US);
            }
        }
        if m.delivered >= self.next_round {
            // A round trip's worth delivered since the last round ended (BBR's rounds).
            self.next_round = self.delivered;
            if self.startup && !app_limited {
                let rate = self.rate.max().map_or(0.0, |(_, r)| r);
                if rate >= self.full_rate * STARTUP_GROWTH {
                    self.full_rate = rate;
                    self.flat_rounds = 0;
                } else {
                    self.flat_rounds += 1;
                    self.startup = self.flat_rounds < STARTUP_ROUNDS;
                }
            }
        }
        if self.app_limited_until != 0 && self.delivered >= self.app_limited_until {
            self.app_limited_until = 0;
        }
        true
    }

    fn note_rtt(&mut self, rtt_us: u64, clean: bool, now_us: u64) {
        let take = match self.min_rtt {
            None => true,
            Some((min, at)) => rtt_us <= min || (clean && now_us.saturating_sub(at) >= MIN_RTT_REFRESH_US),
        };
        if take {
            self.min_rtt = Some((rtt_us, now_us));
        }
    }

    /// A small tail nobody marked, sent a quiet round trip ago with nothing
    /// else out, counts as delivered.
    fn fold(&mut self, now_us: u64) {
        let quiet = self.min_rtt.map_or(QUIET_US, |(rtt, _)| rtt);
        if self.markers.is_empty()
            && self.unmarked > 0
            && self.unmarked <= SMALL
            && self.inflight() == self.unmarked
            && self.last_data_us.is_some_and(|at| now_us.saturating_sub(at) >= quiet)
        {
            self.delivered = self.sent;
            self.unmarked = 0;
        }
    }
}

/// A fixed trace of what a sender asked its pace and what the pace said,
/// shared with the TypeScript half (`vectors/rust.json` `pace`) so both
/// estimators agree call for call. One line per call, whole milliseconds:
///
/// ```text
/// next <t> = M | D <interactive> <bulk>     mark <nonce> <t>     data <len> <t>
/// stop <held 0|1> <idle 0|1> = <0|1>        ans <nonce> <t> = <0|1>
/// rx <len>                                  probe
/// ```
///
/// each followed by ` | <cap> <inflight> <rate or -> <min rtt ms or -> <markers> <draining 0|1> <startup 0|1> <deferring 0|1>`.
/// The sender behind it has endless 16 KiB chunks on a 1 Mbps path with a
/// 70 ms round trip and a deep queue for 11 s (a drain included), runs out of
/// data, waits, then moves to a 50 Mbps path with a 20 ms round trip, and
/// sends a keystroke. Then, back at 1 Mbps, the peer sends bulk this way:
/// first a pacing peer (a probe in every 16 KiB it sends, its queue 0.4 s in
/// front of the answers), then an older one (no probe, its whole window, 3.7 s,
/// in front), and then nothing.
#[cfg(test)]
pub(crate) fn pace_scenario() -> Vec<String> {
    use std::collections::BTreeSet;

    struct Rec {
        pace: Pace,
        ops: Vec<String>,
    }
    impl Rec {
        fn say(&mut self, op: String) {
            let s = self.pace.stats();
            let rate = s.rate.map_or("-".to_string(), |r| (r.floor() as u64).to_string());
            let rtt = s.min_rtt_ms.map_or("-".to_string(), |r| r.to_string());
            self.ops.push(format!(
                "{op} | {} {} {rate} {rtt} {} {} {} {}",
                s.cap,
                s.inflight,
                s.markers,
                u8::from(s.draining),
                u8::from(s.startup),
                u8::from(s.deferring)
            ));
        }
    }
    /// A deep FIFO that drains `rate` bytes a ms; a marker is answered a round
    /// trip (and `back` more, behind the peer's queue) after what is ahead of
    /// it. The peer sends `rx` bytes a ms this way, a probe in every
    /// `probe_every` of them (0: none).
    struct Link {
        rate: u64,
        rtt: u64,
        back: u64,
        rx: u64,
        probe_every: u64,
        free_at: u64,
        rx_at: u64,
        unprobed: u64,
        answers: BTreeSet<(u64, u64)>,
    }
    impl Link {
        fn new(rate: u64, rtt: u64, at: u64) -> Self {
            Self {
                rate,
                rtt,
                back: 0,
                rx: 0,
                probe_every: 0,
                free_at: at,
                rx_at: at,
                unprobed: 0,
                answers: BTreeSet::new(),
            }
        }
        fn push(&mut self, t: u64, bytes: u64, marker: Option<u64>) {
            self.free_at = self.free_at.max(t) + bytes.div_ceil(self.rate);
            if let Some(n) = marker {
                self.answers.insert((self.free_at + self.rtt + self.back, n));
            }
        }
        /// What the peer's traffic brought by `t`.
        fn arrive(&mut self, rec: &mut Rec, t: u64) {
            let mut left = self.rx * t.saturating_sub(self.rx_at);
            self.rx_at = self.rx_at.max(t);
            while self.probe_every > 0 && self.unprobed + left >= self.probe_every {
                let piece = self.probe_every - self.unprobed;
                rec.pace.received(piece as usize);
                rec.say(format!("rx {piece}"));
                rec.pace.peer_probe();
                rec.say("probe".to_string());
                self.unprobed = 0;
                left -= piece;
            }
            if left > 0 {
                rec.pace.received(left as usize);
                rec.say(format!("rx {left}"));
                self.unprobed += left;
            }
        }
    }
    const CHUNK: u64 = 16 * 1024;
    let mut rec = Rec {
        pace: Pace::new(crate::flow::INITIAL_CREDIT as usize),
        ops: Vec::new(),
    };
    let mut nonce = 0u64;
    let mut send = |rec: &mut Rec, link: &mut Link, t: u64, more: bool| {
        let mut mark = |rec: &mut Rec, link: &mut Link| {
            nonce += 1;
            rec.pace.marker_sent(nonce, t * 1000);
            rec.say(format!("mark {nonce} {t}"));
            link.push(t, 0, Some(nonce));
        };
        if !more {
            let tail = rec.pace.stopped(false, true);
            rec.say(format!("stop 0 1 = {}", u8::from(tail)));
            if tail {
                mark(rec, link);
            }
            return;
        }
        loop {
            match rec.pace.next(t * 1000) {
                Next::Marker => {
                    rec.say(format!("next {t} = M"));
                    mark(rec, link);
                }
                Next::Data(b) => {
                    rec.say(format!("next {t} = D {} {}", b.interactive, b.bulk));
                    let len = (b.bulk as u64).min(CHUNK);
                    if len < CHUNK && len < crate::mux::MIN_CUT as u64 {
                        let tail = rec.pace.stopped(true, false);
                        rec.say(format!("stop 1 0 = {}", u8::from(tail)));
                        if tail {
                            mark(rec, link);
                        }
                        return;
                    }
                    rec.pace.data_sent(len as usize, t * 1000);
                    rec.say(format!("data {len} {t}"));
                    link.push(t, len, None);
                }
            }
        }
    };
    let mut run = |rec: &mut Rec, link: &mut Link, from: u64, until: u64| {
        send(rec, link, from, true);
        while let Some((t, n)) = link.answers.pop_first() {
            link.arrive(rec, t);
            let ours = rec.pace.answered(n, t * 1000);
            rec.say(format!("ans {n} {t} = {}", u8::from(ours)));
            send(rec, link, t, t < until);
        }
    };
    let mut slow = Link::new(125, 70, 0);
    run(&mut rec, &mut slow, 0, 11_000);
    let quiet = slow.free_at + 6_000;
    let mut fast = Link::new(6_250, 20, quiet);
    run(&mut rec, &mut fast, quiet, quiet + 120);
    // A keystroke's echo, too small to mark; a quiet round trip later it counts as delivered.
    let t = fast.free_at + 1_000;
    rec.pace.data_sent(60, t * 1000);
    rec.say(format!("data 60 {t}"));
    let tail = rec.pace.stopped(false, true);
    rec.say(format!("stop 0 1 = {}", u8::from(tail)));
    let t = t + 100;
    let next = match rec.pace.next(t * 1000) {
        Next::Marker => "M".to_string(),
        Next::Data(b) => format!("D {} {}", b.interactive, b.bulk),
    };
    rec.say(format!("next {t} = {next}"));
    // Both ways at once at 1 Mbps: a pacing peer, then an older one, then quiet.
    let mut paced = Link::new(125, 70, t + 1_000);
    paced.back = 400;
    paced.rx = 125;
    paced.probe_every = 16 * 1024;
    run(&mut rec, &mut paced, t + 1_000, t + 4_000);
    let at = paced.free_at + 2_000;
    let mut old = Link::new(125, 70, at);
    old.back = 3_700;
    old.rx = 125;
    run(&mut rec, &mut old, at, at + 12_000);
    let at = old.free_at + 1_000;
    let mut alone = Link::new(125, 70, at);
    run(&mut rec, &mut alone, at, at + 2_000);
    rec.ops
}

#[cfg(test)]
mod tests;
