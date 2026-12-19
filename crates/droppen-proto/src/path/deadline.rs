//! Direct-path deadlines and link-rate estimation.

use super::{
    Via, ASSUMED_BYTES_PER_MS, BULK_RECENT_MS, DIRECT_TIMEOUT_MAX_MS, DIRECT_TIMEOUT_MS, LOAD_FACTOR, RATE_DECAY_MS, RATE_SAMPLE_BYTES,
    UNACKED_TIMEOUT_MS,
};

/// Which of the direct path's deadlines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectTimer {
    /// Nothing came over it ([`DIRECT_TIMEOUT_MS`]).
    Silence,
    /// Frames sent on it wait for an acknowledgement while it makes no
    /// progress ([`UNACKED_TIMEOUT_MS`]).
    Progress,
}

impl DirectTimer {
    /// The constant's name, as logs say it.
    pub fn name(self) -> &'static str {
        match self {
            DirectTimer::Silence => "DIRECT_TIMEOUT_MS",
            DirectTimer::Progress => "UNACKED_TIMEOUT_MS",
        }
    }
}

/// What the direct path carries, as one side sees it: what
/// [`direct_deadline`] stretches the deadlines by.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct DirectLoad {
    /// The latest round trip a probe measured on the direct path (ms).
    pub rtt_ms: Option<f64>,
    /// Sent on the direct path and not acknowledged yet (bytes).
    pub unacked_bytes: usize,
    /// The slowest the channel's link has lately carried, on either path and
    /// either way (bytes/ms; `None`: not measured yet).
    pub bytes_per_ms: Option<f64>,
    /// The frames waiting for an acknowledgement left right behind this
    /// side's own bulk on the hub path.
    pub relay_bulk_sent: bool,
    /// The peer's bulk has been coming over the hub path (a message of
    /// [`RATE_SAMPLE_BYTES`] or more, within [`BULK_RECENT_MS`] of the latest
    /// arrival).
    pub relay_bulk_received: bool,
    /// The peer's bulk has been coming over the direct path (the same, there).
    pub direct_bulk_received: bool,
}

/// One of the direct path's deadlines, and what made it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DirectDeadline {
    /// How long the path may go without (ms): `floor_ms + load_ms`, at most
    /// [`DIRECT_TIMEOUT_MAX_MS`].
    pub limit_ms: f64,
    /// The deadline of a path that carries nothing much: the timer's constant
    /// — for no progress, ten round trips if longer, and
    /// [`DIRECT_TIMEOUT_MS`] while the peer's bulk is on its way here.
    pub floor_ms: f64,
    /// What the path carries adds: [`LOAD_FACTOR`] times `ahead_bytes` at
    /// `bytes_per_ms`.
    pub load_ms: f64,
    /// The bytes that may stand ahead of the next sign of life.
    pub ahead_bytes: usize,
    /// The rate they were timed at (bytes/ms): the measured one, or
    /// [`ASSUMED_BYTES_PER_MS`].
    pub bytes_per_ms: f64,
}

/// How long the direct path may go without bringing anything
/// ([`DirectTimer::Silence`]) or, while frames sent on it wait for an
/// acknowledgement, without progress ([`DirectTimer::Progress`]), given what
/// it carries.
///
/// A round trip measured idle says nothing about a loaded path: on a
/// 1 Mbit/s link with half a megabyte queued, the next acknowledgement can be
/// seconds away while the link delivers all along — and on a link both paths
/// share, the hub path's backlog stands ahead of the direct path's frames
/// too. So the deadline is the timer's floor plus [`LOAD_FACTOR`] times the
/// time the bytes that may stand ahead of the next sign of life need at the
/// slowest rate the link has lately carried:
///
/// - for no progress, what this side has unacknowledged on the direct path;
///   plus a whole hub window ([`crate::flow::INITIAL_CREDIT`]) when bulk
///   crossed the hub path either way just before (this side's frames, or the
///   peer's answers, wait behind it); plus one whole message when the peer
///   has been sending bulk over the direct path (its acknowledgement rides
///   behind it). While the peer's bulk is on its way here, the
///   acknowledgement waited for is behind it, so no progress is no sooner a
///   sign of death than silence: the floor is [`DIRECT_TIMEOUT_MS`] then;
/// - for silence, only what the peer may have ahead of anything it sends: a
///   hub window when its bulk has been coming over the hub path, one message
///   when over the direct path. What this side has outstanding does not
///   delay the peer's probes, acknowledgements or answers' way back.
///
/// A path that carries nothing much keeps the floors (1.5 s and 3.5 s); none
/// waits longer than [`DIRECT_TIMEOUT_MAX_MS`]. Progress at any rate resets
/// the no-progress clock, and anything arriving the silence one, so a slow
/// path is kept as long as it moves; a dead one is let go by the cap at the
/// latest. The page's `directDeadline` (`web/src/lib/e2e/path.ts`) is the
/// same arithmetic, pinned by the vectors.
pub fn direct_deadline(timer: DirectTimer, load: &DirectLoad) -> DirectDeadline {
    let progress = timer == DirectTimer::Progress;
    let peer_bulk = load.relay_bulk_received || load.direct_bulk_received;
    let floor_ms = if progress {
        let base = if peer_bulk { DIRECT_TIMEOUT_MS } else { UNACKED_TIMEOUT_MS };
        (base as f64).max(10.0 * load.rtt_ms.unwrap_or(0.0))
    } else {
        DIRECT_TIMEOUT_MS as f64
    };
    let window = crate::flow::INITIAL_CREDIT as usize;
    let mut ahead_bytes = 0;
    if progress {
        ahead_bytes += load.unacked_bytes;
        if load.relay_bulk_sent || load.relay_bulk_received {
            ahead_bytes += window;
        }
    } else if load.relay_bulk_received {
        ahead_bytes += window;
    }
    if load.direct_bulk_received {
        ahead_bytes += crate::frame::MAX_PAYLOAD_LEN;
    }
    let bytes_per_ms = load.bytes_per_ms.filter(|r| *r > 0.0).unwrap_or(ASSUMED_BYTES_PER_MS);
    let load_ms = (LOAD_FACTOR * ahead_bytes as f64) / bytes_per_ms;
    DirectDeadline {
        limit_ms: (floor_ms + load_ms).min(DIRECT_TIMEOUT_MAX_MS as f64),
        floor_ms,
        load_ms,
        ahead_bytes,
        bytes_per_ms,
    }
}

/// The next estimate of how fast the link carries, after `sample`
/// (bytes/ms): half the way down to a slower sample, a quarter of the way up
/// to a faster one — the deadlines lean to the slower evidence, so a link
/// that just got busier is not judged by how fast it was, without one
/// sample deciding.
pub fn next_rate(rate: Option<f64>, sample: f64) -> f64 {
    match rate {
        None => sample,
        Some(r) if sample < r => r + (sample - r) / 2.0,
        Some(r) => r + (sample - r) / 4.0,
    }
}

/// `rate` (bytes/ms) after `age_ms` without a new sample: faded towards
/// [`ASSUMED_BYTES_PER_MS`], halfway at [`RATE_DECAY_MS`].
pub fn decayed_rate(rate: f64, age_ms: f64) -> f64 {
    let decay = RATE_DECAY_MS as f64;
    ASSUMED_BYTES_PER_MS + ((rate - ASSUMED_BYTES_PER_MS) * decay) / (decay + age_ms.max(0.0))
}

/// A run of the peer's bulk arriving back to back over one path.
#[derive(Debug, Clone, Copy)]
struct BulkRun {
    from_ms: f64,
    last_ms: f64,
    bytes: usize,
}

/// The rate the direct path's deadlines time the bytes ahead at
/// ([`DirectLoad::bytes_per_ms`]): how fast the channel's link has lately
/// carried, on either path and either way. Its own estimate, for the
/// deadlines alone, and only from evidence that the link — not the
/// application or a round trip — set the pace:
///
/// - acknowledgements of what this side sent on the direct path, gathered
///   while at least [`RATE_SAMPLE_BYTES`] still waited behind each of them
///   (the sender stayed backlogged), into a sample once it holds that many
///   bytes and spans two round trips; a drained pipe drops what was
///   gathered;
/// - the peer's bulk arriving back to back over one path (each message of
///   [`RATE_SAMPLE_BYTES`] or more, within [`BULK_RECENT_MS`] of the one
///   before): the bytes after the first over the time since it came, under
///   the same two thresholds.
///
/// Samples move it with [`next_rate`]; read, it fades towards the assumed
/// rate with the time since the last one ([`decayed_rate`], counted to the
/// latest arrival, so a silent path's deadlines do not move). A new direct
/// path starts it afresh. Times are milliseconds. The page's `DeadlineRate`
/// (`web/src/lib/e2e/path.ts`) is the same, pinned by the vectors.
#[derive(Debug, Clone, Default)]
pub struct DeadlineRate {
    rate: Option<f64>,
    sampled_at_ms: f64,
    acked_bytes: usize,
    acked_from_ms: Option<f64>,
    last_acked_ms: Option<f64>,
    /// The hub path's run, and the direct path's.
    runs: [Option<BulkRun>; 2],
}

impl DeadlineRate {
    /// The estimate as of `heard_ms` (the latest arrival), faded with the
    /// time since its last sample; `None` before one.
    pub fn value(&self, heard_ms: f64) -> Option<f64> {
        self.rate.map(|r| decayed_rate(r, heard_ms - self.sampled_at_ms))
    }

    fn sample(&mut self, bytes: usize, span_ms: f64, rtt_ms: Option<f64>, now_ms: f64) -> bool {
        if bytes < RATE_SAMPLE_BYTES || span_ms <= 0.0 || span_ms < 2.0 * rtt_ms.unwrap_or(0.0) {
            return false;
        }
        let faded = self.rate.map(|r| decayed_rate(r, now_ms - self.sampled_at_ms));
        self.rate = Some(next_rate(faded, bytes as f64 / span_ms));
        self.sampled_at_ms = now_ms;
        true
    }

    /// An acknowledgement freed `freed_bytes` sent on the direct path at
    /// `now_ms`, the oldest of them sent at `oldest_sent_ms`, with
    /// `left_bytes` still unacknowledged after it.
    pub fn acked(&mut self, freed_bytes: usize, oldest_sent_ms: f64, left_bytes: usize, now_ms: f64, rtt_ms: Option<f64>) {
        // From the previous acknowledgement, or from when the oldest left if the pipe had been empty.
        let from = *self
            .acked_from_ms
            .get_or_insert(self.last_acked_ms.map_or(oldest_sent_ms, |last| last.max(oldest_sent_ms)));
        self.last_acked_ms = Some(now_ms);
        self.acked_bytes += freed_bytes;
        if left_bytes < RATE_SAMPLE_BYTES {
            // Not backlogged (any more): the application, not the link, set this pace.
            self.acked_bytes = 0;
            self.acked_from_ms = None;
            return;
        }
        if self.sample(self.acked_bytes, now_ms - from, rtt_ms, now_ms) {
            self.acked_bytes = 0;
            self.acked_from_ms = Some(now_ms);
        }
    }

    /// A message of `len` bytes came over `via` at `now_ms`.
    pub fn heard(&mut self, via: Via, len: usize, now_ms: f64, rtt_ms: Option<f64>) {
        if len < RATE_SAMPLE_BYTES {
            return;
        }
        let i = match via {
            Via::Relay => 0,
            Via::Direct => 1,
        };
        let Some(mut run) = self.runs[i].filter(|run| now_ms - run.last_ms <= BULK_RECENT_MS as f64) else {
            self.runs[i] = Some(BulkRun {
                from_ms: now_ms,
                last_ms: now_ms,
                bytes: 0,
            });
            return;
        };
        run.last_ms = now_ms;
        run.bytes += len;
        if self.sample(run.bytes, now_ms - run.from_ms, rtt_ms, now_ms) {
            run.from_ms = now_ms;
            run.bytes = 0;
        }
        self.runs[i] = Some(run);
    }

    /// Drop what is being gathered (the times are not the link's).
    pub fn restart(&mut self) {
        self.acked_bytes = 0;
        self.acked_from_ms = None;
        self.last_acked_ms = None;
        self.runs = [None, None];
    }

    /// A new direct path: start afresh.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}
