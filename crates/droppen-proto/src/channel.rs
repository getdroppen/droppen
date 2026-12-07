//! An established end-to-end channel on one hub `ch`: the Noise transport and
//! the sub-stream multiplexer glued together, sans-IO.
//!
//! Outbound, every mux frame becomes one transport message and so one `DATA`
//! frame; inbound, every `DATA` frame on this `ch` is one transport message.
//! The hub sees a `DATA` frame's length and timing and nothing else.
//!
//! # Two paths
//!
//! A channel whose two ends negotiated [`crate::path::CLIENT_FEATURE`] is made
//! with [`Session::with_paths`]: every mux frame then travels in a sequenced
//! [`Envelope`] ([`crate::path::Lanes`]), and a second transport — a Noise
//! session run over a WebRTC DataChannel ([`crate::path`]) — can be attached
//! with [`Session::attach_direct`]. While it is attached, new frames go that
//! way ([`Wire::Direct`]); frames sent there are kept until the peer
//! acknowledges them. When it fails (the DataChannel closes, nothing comes
//! over it for [`DIRECT_TIMEOUT_MS`](crate::path::DIRECT_TIMEOUT_MS), what it
//! carries waits for an acknowledgement while the path makes no progress for
//! [`UNACKED_TIMEOUT_MS`](crate::path::UNACKED_TIMEOUT_MS) or ten round
//! trips — both stretched by what the path carries,
//! [`crate::path::direct_deadline`] — a message on it does not open, or the
//! peer says so with [`Envelope::Down`]), [`Session::detach_direct`] sends
//! everything unacknowledged again over the hub, and the receiver drops what
//! it already had. So the multiplexer above never sees a frame lost,
//! repeated or out of order, whichever way each one went.
//!
//! The direct path is probed every [`DIRECT_PROBE_MS`] (its keep-alive, and
//! its round-trip time); the hub path every [`RELAY_PROBE_MS`] when
//! [`PathOptions::probe_relay`] asks for it (the device does, for the path
//! indicator). Timers are driven by [`Session::tick`] at
//! [`Session::next_deadline_us`]. Path times are microseconds of the same wall
//! clock the transports use for rekeying (in milliseconds).
//!
//! # Pacing
//!
//! A session with paths that is told to ([`Session::set_pacing`]; the
//! [`crate::driver`] does) keeps what it has in flight on the path carrying
//! new frames near what that path delivers in a round trip
//! ([`crate::pace`]), well below the hub window or the direct path's limit on
//! a slow link: it follows its data with markers (probes whose answers only
//! the pace hears) and polls the multiplexer within the budget the cap leaves.
//! Each path has its own pace; a direct path starts from the hub path's rate
//! and the hub path, back in use, from the direct one's if it has none.
//! Without pacing a session sends as before.

use std::collections::{HashMap, VecDeque};

use thiserror::Error;

use crate::flow::INITIAL_CREDIT;
use crate::frame::Frame;
use crate::mux::{Budget, Mux, MuxError, MuxEvent, MuxFrame, Role};
use crate::noise::{ChannelError, Transport};
use crate::pace::{Next, Pace, PaceStats};
use crate::path::{
    direct_deadline, DcMessage, DeadlineRate, DirectDeadline, DirectLoad, DirectTimer, DownReason, Envelope, LaneStats, Lanes, PathError, Via,
    ASSUMED_BYTES_PER_MS, BULK_RECENT_MS, DIRECT_PROBE_MS, RATE_SAMPLE_BYTES, RELAY_BULK_AHEAD_MAX_MS, RELAY_PROBE_MS, UNACKED_LIMIT,
};

#[derive(Debug, Error, PartialEq, Eq)]
pub enum SessionError {
    #[error(transparent)]
    Channel(#[from] ChannelError),
    #[error(transparent)]
    Mux(#[from] MuxError),
    #[error(transparent)]
    Path(#[from] PathError),
}

/// A sealed frame, and the stream data it carried (`(sid, len)`), if any.
pub type Polled = (Frame, Option<(u32, usize)>);

/// A sealed message for one of the paths, and the stream data it carried.
pub type PolledWire = (Wire, Option<(u32, usize)>);

/// Where a sealed message goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Wire {
    /// A `DATA` frame for the hub.
    Relay(Frame),
    /// One DataChannel message ([`DcMessage::Sealed`], encoded).
    Direct(Vec<u8>),
}

/// Which paths can take a message right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Room {
    pub relay: bool,
    pub direct: bool,
}

/// How a two-path session behaves.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PathOptions {
    /// Probe the hub path every [`RELAY_PROBE_MS`] for its round-trip time.
    pub probe_relay: bool,
}

/// Something about the paths the owner may want to know.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PathEvent {
    /// A direct path was attached; new frames go that way.
    DirectUp,
    /// The direct path is no longer used (`remote`: the peer said so); `why`
    /// says what gave it up, for the logs.
    DirectDown { reason: DownReason, remote: bool, why: &'static str },
    /// A probe came back.
    Rtt { via: Via, ms: f64 },
}

/// The paths' state, for logs and the path indicator.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PathStats {
    pub direct: bool,
    /// The latest round trip a probe measured on the hub path; never a guess.
    pub relay_rtt_ms: Option<f64>,
    pub direct_rtt_ms: Option<f64>,
    /// How long the oldest hub probe still out had gone unanswered (or waited
    /// for credit to leave), as of the latest probe tick or answer (`None`
    /// with none out then): the hub path is at least that slow. Kept apart
    /// from [`PathStats::relay_rtt_ms`].
    ///
    /// This and [`PathStats::relay_quiet_ms`] mirror the page's
    /// `relayProbeAgeMs` / `relayQuietMs` (`web/src/lib/e2e/channel.ts`), so
    /// the two halves of the protocol keep the same stats the same way and
    /// the ported tests pin both. Only the page acts on them (it replaces a
    /// channel whose hub path is gone, `relayPathGone`, and not while a direct
    /// path carries the channel: that judgment also reads how long since
    /// anything came in either way, which only the page's driver keeps); the
    /// agent never probes the hub path, and a headless device only reports
    /// them, so nothing here mirrors the judgment.
    pub relay_probe_age_ms: Option<f64>,
    /// How long nothing had arrived on the hub path at that same moment
    /// (`None` with no probe out): a slow path keeps delivering, a gone one
    /// does not.
    pub relay_quiet_ms: Option<f64>,
    pub ups: u32,
    pub downs: u32,
    pub lanes: LaneStats,
}

/// The most probes outstanding at once on each path (the oldest of that
/// path's is forgotten): a direct path's probes, seconds late behind its own
/// traffic, never push out the hub path's, whose age judges the channel.
const MAX_PROBES: usize = 16;

/// A direct path given up on a deadline: which, after how long, and what the
/// deadline was made of ([`Session::last_direct_timeout`], for logs).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DirectTimeout {
    pub timer: DirectTimer,
    /// How long the path had gone without (ms).
    pub elapsed_ms: f64,
    pub deadline: DirectDeadline,
    pub load: DirectLoad,
}

/// Milliseconds as whole microseconds.
fn us(ms: f64) -> u64 {
    (ms * 1000.0) as u64
}

struct Paths {
    opts: PathOptions,
    lanes: Lanes,
    direct: Option<Transport>,
    /// Envelopes for the hub path outside the multiplexer's order: a `DOWN`,
    /// probes and their answers. They go ahead of everything else there.
    out_relay: VecDeque<Envelope>,
    /// What a direct path that failed did not deliver (sequenced already), to
    /// send again over the hub ahead of anything new, behind `out_relay`.
    resend_relay: VecDeque<Envelope>,
    /// Probes and their answers for the direct path.
    out_direct: VecDeque<Envelope>,
    probes: HashMap<u64, (Via, u64)>,
    /// Hub probes queued and not sent yet, and since when (µs): the hub window
    /// is spent and the peer has handed no credit back. One that cannot leave
    /// says the hub path is as slow as one unanswered.
    unsent_relay_probes: HashMap<u64, u64>,
    next_nonce: u64,
    last_direct_rx_us: u64,
    /// When the direct path last showed it delivers: the peer's data arrived
    /// over it, or an acknowledgement freed frames sent over it. Probes do
    /// not count: they say the peer is there, not that what this side sent
    /// got through.
    last_direct_progress_us: u64,
    next_direct_probe_us: u64,
    next_relay_probe_us: u64,
    /// When anything last arrived for this channel over the hub: a `DATA`
    /// frame (data, an acknowledgement, a probe or its answer) or a `CREDIT`.
    last_relay_rx_us: u64,
    /// The rate the direct path's deadlines time the bytes ahead at
    /// ([`DeadlineRate`]).
    deadline_rate: DeadlineRate,
    /// When bulk (a message of [`RATE_SAMPLE_BYTES`] or more) last came over
    /// the hub path, and over the direct path.
    bulk_in_relay_us: Option<u64>,
    bulk_in_direct_us: Option<u64>,
    /// When this side last sealed bulk for the hub path.
    relay_bulk_out_us: Option<u64>,
    last_timeout: Option<DirectTimeout>,
    events: VecDeque<PathEvent>,
    stats: PathStats,
    /// Whether new frames go by the paths' paces ([`Session::set_pacing`]).
    pacing: bool,
    /// The hub path's pace (for the channel's life), and the direct path's
    /// while one is attached.
    relay_pace: Pace,
    direct_pace: Option<Pace>,
}

pub struct Session {
    ch: u32,
    transport: Transport,
    mux: Mux,
    paths: Option<Paths>,
}

impl Session {
    pub fn new(ch: u32, transport: Transport, role: Role) -> Self {
        Self {
            ch,
            transport,
            mux: Mux::new(role),
            paths: None,
        }
    }

    /// A session whose ends negotiated [`crate::path::CLIENT_FEATURE`]: every
    /// frame sequenced, and a direct path can be attached.
    pub fn with_paths(ch: u32, transport: Transport, role: Role, opts: PathOptions, now_us: u64) -> Self {
        Self {
            ch,
            transport,
            mux: Mux::new(role),
            paths: Some(Paths {
                opts,
                lanes: Lanes::new(),
                direct: None,
                out_relay: VecDeque::new(),
                resend_relay: VecDeque::new(),
                out_direct: VecDeque::new(),
                probes: HashMap::new(),
                unsent_relay_probes: HashMap::new(),
                next_nonce: 1,
                last_direct_rx_us: now_us,
                last_direct_progress_us: now_us,
                next_direct_probe_us: now_us,
                // The first hub probe goes out at once, so the indicator has a number.
                next_relay_probe_us: now_us,
                last_relay_rx_us: now_us,
                deadline_rate: DeadlineRate::default(),
                bulk_in_relay_us: None,
                bulk_in_direct_us: None,
                relay_bulk_out_us: None,
                last_timeout: None,
                events: VecDeque::new(),
                stats: PathStats::default(),
                pacing: false,
                relay_pace: Pace::new(INITIAL_CREDIT as usize),
                direct_pace: None,
            }),
        }
    }

    /// Keep what is in flight on each path near what it delivers in a round
    /// trip ([`crate::pace`]), or send as the windows allow (`false`, the
    /// default). Only a session with paths can: the markers are envelopes.
    pub fn set_pacing(&mut self, on: bool) {
        if let Some(p) = self.paths.as_mut() {
            p.pacing = on;
        }
    }

    /// The pace of the path new frames go on, while pacing.
    pub fn pace_stats(&self) -> Option<PaceStats> {
        let p = self.paths.as_ref().filter(|p| p.pacing)?;
        Some(p.direct_pace.as_ref().unwrap_or(&p.relay_pace).stats())
    }

    pub fn ch(&self) -> u32 {
        self.ch
    }

    pub fn mux(&mut self) -> &mut Mux {
        &mut self.mux
    }

    /// The hub channel's transport.
    pub fn transport(&self) -> &Transport {
        &self.transport
    }

    pub fn has_paths(&self) -> bool {
        self.paths.is_some()
    }

    /// Whether new frames go over a direct path now.
    pub fn direct_active(&self) -> bool {
        self.paths.as_ref().is_some_and(|p| p.direct.is_some())
    }

    pub fn stats(&self) -> PathStats {
        self.paths.as_ref().map_or_else(PathStats::default, |p| {
            let mut s = p.stats;
            s.direct = p.direct.is_some();
            s.lanes = p.lanes.stats();
            s
        })
    }

    /// The latest time a deadline gave the direct path up: which, after how
    /// long, and what the deadline was made of.
    pub fn last_direct_timeout(&self) -> Option<DirectTimeout> {
        self.paths.as_ref().and_then(|p| p.last_timeout)
    }

    /// What happened to the paths since the last call.
    pub fn take_events(&mut self) -> Vec<PathEvent> {
        self.paths.as_mut().map(|p| p.events.drain(..).collect()).unwrap_or_default()
    }

    /// Start sending over a direct path whose handshake has just completed. A
    /// direct path already attached is let go first (its unacknowledged frames
    /// go again over the hub).
    pub fn attach_direct(&mut self, transport: Transport, now_us: u64) -> Result<(), SessionError> {
        let Some(p) = self.paths.as_mut() else {
            return Err(PathError::Protocol("this channel did not negotiate paths").into());
        };
        if p.direct.is_some() {
            p.detach(DownReason::Closed, false);
        }
        p.direct = Some(transport);
        p.last_direct_rx_us = now_us;
        p.last_direct_progress_us = now_us;
        p.next_direct_probe_us = now_us;
        p.out_direct.clear();
        p.attached();
        // A new path: its own round trip to measure, the hub path's rate to start from.
        p.direct_pace = Some(Pace::seeded(UNACKED_LIMIT, p.relay_pace.rate_sample()));
        p.stats.ups += 1;
        p.events.push_back(PathEvent::DirectUp);
        Ok(())
    }

    /// Stop using the direct path: everything sent there and not acknowledged
    /// goes again over the hub, after a `DOWN` that tells the peer to stop too
    /// (`tell_peer`, unless it was the peer that said so).
    pub fn detach_direct(&mut self, reason: DownReason, tell_peer: bool) {
        self.detach_direct_because(reason, tell_peer, "its owner let it go (the DataChannel closed, or by hand)");
    }

    fn detach_direct_because(&mut self, reason: DownReason, tell_peer: bool, why: &'static str) {
        if let Some(p) = self.paths.as_mut() {
            if p.direct.is_some() {
                p.detach(reason, tell_peer);
                p.events.push_back(PathEvent::DirectDown { reason, remote: false, why });
            }
        }
    }

    /// Everything the multiplexer can send right now, sealed into `DATA` frames
    /// (the hub path only).
    pub fn flush(&mut self, now_ms: u64) -> Result<Vec<Frame>, SessionError> {
        self.flush_observed(now_ms, |_, _| {})
    }

    /// [`Session::flush`], telling `on_data(sid, len)` about every chunk of
    /// stream data that leaves — so a producer feeding a stream can be held
    /// back while what it queued has not gone yet.
    pub fn flush_observed(&mut self, now_ms: u64, mut on_data: impl FnMut(u32, usize)) -> Result<Vec<Frame>, SessionError> {
        let mut out = Vec::new();
        while let Some((frame, data)) = self.poll_frame(now_ms)? {
            if let Some((sid, len)) = data {
                on_data(sid, len);
            }
            out.push(frame);
        }
        Ok(out)
    }

    /// The next frame for the hub, sealed, if there is one — for a caller
    /// that has to stop when the hub's credit runs out and has no direct path.
    pub fn poll_frame(&mut self, now_ms: u64) -> Result<Option<Polled>, SessionError> {
        let room = Room { relay: true, direct: false };
        Ok(match self.poll(now_ms.saturating_mul(1000), room)? {
            Some((Wire::Relay(frame), data)) => Some((frame, data)),
            Some((Wire::Direct(_), _)) => unreachable!("no room on the direct path"),
            None => None,
        })
    }

    /// The next sealed message for a path with room, if there is one. The
    /// `(sid, len)` is the stream data it carried, if any.
    pub fn poll(&mut self, now_us: u64, room: Room) -> Result<Option<PolledWire>, SessionError> {
        let now_ms = now_us / 1000;
        let Some(p) = self.paths.as_mut() else {
            if !room.relay {
                return Ok(None);
            }
            let Some(frame) = self.mux.poll() else { return Ok(None) };
            let data = data_of(&frame);
            let sealed = self.transport.seal(now_ms, &frame.encode())?;
            return Ok(Some((
                Wire::Relay(Frame::Data {
                    ch: self.ch,
                    payload: sealed,
                }),
                data,
            )));
        };
        // Queued envelopes for each path first: on the hub path its control
        // (a `DOWN`, probes and their answers: small, and timed by the peer),
        // then what a fallback resends, which must go before anything newer.
        if room.relay {
            if let Some(env) = p.out_relay.pop_front() {
                p.note_probe(&env, Via::Relay, now_us);
                let plain = env.encode();
                p.sent_relay(plain.len(), now_us);
                let sealed = self.transport.seal(now_ms, &plain)?;
                return Ok(Some((
                    Wire::Relay(Frame::Data {
                        ch: self.ch,
                        payload: sealed,
                    }),
                    None,
                )));
            }
            if !p.resend_relay.is_empty() && p.pacing && p.direct.is_none() && p.relay_pace.marker_due() {
                // Resends carry no markers of their own: one in every so much, so a
                // peer that paces does not take them for an older peer's bulk.
                return Ok(Some((self.marker(Via::Relay, now_us)?, None)));
            }
            if let Some(env) = p.resend_relay.pop_front() {
                let plain = env.encode();
                p.sent_relay(plain.len(), now_us);
                let sealed = self.transport.seal(now_ms, &plain)?;
                // Paced when the hub path is the one carrying (a new direct path may have taken over since).
                if p.pacing && p.direct.is_none() {
                    p.relay_pace.data_sent(sealed.len(), now_us);
                }
                return Ok(Some((
                    Wire::Relay(Frame::Data {
                        ch: self.ch,
                        payload: sealed,
                    }),
                    None,
                )));
            }
        }
        if room.direct && p.direct.is_some() {
            if let Some(env) = p.out_direct.pop_front() {
                p.note_probe(&env, Via::Direct, now_us);
                let sealed = p.direct.as_mut().expect("checked").seal(now_ms, &env.encode())?;
                return Ok(Some((Wire::Direct(DcMessage::Sealed(sealed).encode()), None)));
            }
        }
        let via = if p.direct.is_some() { Via::Direct } else { Via::Relay };
        if !p.path_room(room) {
            return Ok(None);
        }
        // New frames on the direct path also wait while too much it carries
        // is unacknowledged; an acknowledgement never does (it is not kept).
        let data_room = via == Via::Relay || p.lanes.unacked_bytes() < UNACKED_LIMIT;
        // And, pacing, for what the path's cap leaves (a marker first, when one is due).
        let pending = p.pacing && self.mux.has_pending();
        let mut budget = Budget::UNLIMITED;
        if pending && data_room {
            match p.pace(via).next(now_us) {
                Next::Marker => return Ok(Some((self.marker(via, now_us)?, None))),
                Next::Data(b) => budget = b,
            }
        }
        let frame = if data_room { self.mux.poll_within(budget) } else { None };
        let p = self.paths.as_mut().expect("paths");
        let (env, data) = if let Some(frame) = frame {
            let data = data_of(&frame);
            (p.lanes.stamp_at(frame.encode(), via == Via::Direct, now_ms), data)
        } else if p.pacing && p.pace(via).stopped(pending, !self.mux.has_queued()) {
            // Sending stopped: a marker after what went, so its delivery is heard.
            return Ok(Some((self.marker(via, now_us)?, None)));
        } else if p.lanes.ack_due_ms().is_some_and(|due| due <= now_ms) {
            (Envelope::Ack { ack: p.lanes.take_ack() }, None)
        } else {
            return Ok(None);
        };
        // Stream data counts against the cap; the multiplexer's own frames do not.
        let paced = p.pacing && data.is_some();
        let wire = match via {
            Via::Relay => {
                let plain = env.encode();
                p.sent_relay(plain.len(), now_us);
                let sealed = self.transport.seal(now_ms, &plain)?;
                (
                    Wire::Relay(Frame::Data {
                        ch: self.ch,
                        payload: sealed,
                    }),
                    data,
                )
            }
            Via::Direct => {
                let sealed = p.direct.as_mut().expect("checked").seal(now_ms, &env.encode())?;
                (Wire::Direct(DcMessage::Sealed(sealed).encode()), data)
            }
        };
        if paced {
            let len = match &wire.0 {
                Wire::Relay(Frame::Data { payload, .. }) => payload.len(),
                Wire::Relay(_) => 0,
                Wire::Direct(message) => message.len(),
            };
            p.pace(via).data_sent(len, now_us);
        }
        Ok(Some(wire))
    }

    /// A marker (a probe only the pace hears the answer to) for `via`, sealed.
    fn marker(&mut self, via: Via, now_us: u64) -> Result<Wire, SessionError> {
        let now_ms = now_us / 1000;
        let p = self.paths.as_mut().expect("paths");
        let nonce = p.nonce();
        p.pace(via).marker_sent(nonce, now_us);
        let env = Envelope::Probe { nonce }.encode();
        Ok(match via {
            Via::Relay => Wire::Relay(Frame::Data {
                ch: self.ch,
                payload: self.transport.seal(now_ms, &env)?,
            }),
            Via::Direct => Wire::Direct(DcMessage::Sealed(p.direct.as_mut().expect("a direct pace with a direct path").seal(now_ms, &env)?).encode()),
        })
    }

    /// One `DATA` payload from the hub (milliseconds). Any error is fatal to
    /// the channel.
    pub fn receive(&mut self, payload: &[u8], now_ms: u64) -> Result<Vec<MuxEvent>, SessionError> {
        self.receive_relay(payload, now_ms.saturating_mul(1000))
    }

    /// One `DATA` payload from the hub. Any error is fatal to the channel.
    pub fn receive_relay(&mut self, payload: &[u8], now_us: u64) -> Result<Vec<MuxEvent>, SessionError> {
        let plaintext = self.transport.open(payload)?;
        if self.paths.is_none() {
            let frame = MuxFrame::decode(&plaintext).map_err(MuxError::from)?;
            return Ok(self.mux.receive(frame)?.into_iter().collect());
        }
        self.heard_relay(now_us);
        if let Some(p) = self.paths.as_mut() {
            p.heard_bulk(Via::Relay, payload.len(), now_us);
            if p.pacing {
                p.relay_pace.received(payload.len());
            }
        }
        let env = Envelope::decode(&plaintext).map_err(PathError::from)?;
        self.on_envelope(env, Via::Relay, now_us)
    }

    /// Something for this channel came over the hub (a `DATA` frame, or a
    /// `CREDIT`): the hub path still carries, however late its probes are
    /// answered.
    pub fn heard_relay(&mut self, now_us: u64) {
        if let Some(p) = self.paths.as_mut() {
            p.last_relay_rx_us = p.last_relay_rx_us.max(now_us);
        }
    }

    /// One DataChannel message. Trouble with the direct path itself (a message
    /// that does not open or parse) lets the direct path go — the hub path
    /// carries on; only a violation in what it carried is fatal.
    pub fn receive_direct(&mut self, message: &[u8], now_us: u64) -> Result<Vec<MuxEvent>, SessionError> {
        let Some(p) = self.paths.as_mut() else {
            return Ok(Vec::new());
        };
        let Some(direct) = p.direct.as_mut() else {
            // Left over from a direct path already let go.
            return Ok(Vec::new());
        };
        let opened = match DcMessage::decode(message) {
            Ok(DcMessage::Sealed(sealed)) => direct.open(&sealed).ok(),
            _ => None,
        };
        let env = match opened.map(|plain| Envelope::decode(&plain)) {
            // `DOWN` belongs on the hub path only.
            Some(Ok(Envelope::Down { .. })) | Some(Err(_)) | None => {
                self.detach_direct_because(DownReason::Failed, true, "a message on it did not open");
                return Ok(Vec::new());
            }
            Some(Ok(env)) => env,
        };
        p.last_direct_rx_us = now_us;
        p.heard_bulk(Via::Direct, message.len(), now_us);
        if p.pacing {
            if let Some(pace) = p.direct_pace.as_mut() {
                pace.received(message.len());
            }
        }
        self.on_envelope(env, Via::Direct, now_us)
    }

    fn on_envelope(&mut self, env: Envelope, via: Via, now_us: u64) -> Result<Vec<MuxEvent>, SessionError> {
        let p = self.paths.as_mut().expect("paths");
        let mut events = Vec::new();
        match env {
            Envelope::Data { seq, ack, frame } => {
                p.acked(ack, now_us)?;
                if via == Via::Direct {
                    p.last_direct_progress_us = now_us;
                }
                for bytes in p.lanes.receive(seq, frame, via == Via::Direct, now_us / 1000)? {
                    let frame = MuxFrame::decode(&bytes).map_err(MuxError::from)?;
                    if let Some(event) = self.mux.receive(frame)? {
                        events.push(event);
                    }
                }
            }
            Envelope::Ack { ack } => p.acked(ack, now_us)?,
            Envelope::Probe { nonce } => {
                if p.pacing {
                    // How often the peer marks what it sends tells a pacing peer from an older one.
                    p.pace(via).peer_probe();
                }
                // Answered at once, with any acknowledgement owed: a side whose
                // timers are held back (a page in a background tab) still
                // acknowledges once per probe, which comes from the other side.
                let owed = (p.lanes.owed() > 0).then(|| Envelope::Ack { ack: p.lanes.take_ack() });
                let out = match via {
                    Via::Relay => &mut p.out_relay,
                    Via::Direct => &mut p.out_direct,
                };
                out.push_back(Envelope::ProbeAck { nonce });
                out.extend(owed);
            }
            Envelope::ProbeAck { nonce } => {
                if p.pacing && !p.probes.contains_key(&nonce) {
                    // One of the paces' markers, or nothing this side remembers.
                    p.pace(via).answered(nonce, now_us);
                } else if let Some((sent_via, sent_us)) = p.probes.remove(&nonce) {
                    if sent_via == via {
                        let ms = now_us.saturating_sub(sent_us) as f64 / 1000.0;
                        match via {
                            Via::Relay => p.stats.relay_rtt_ms = Some(ms),
                            Via::Direct => p.stats.direct_rtt_ms = Some(ms),
                        }
                        p.events.push_back(PathEvent::Rtt { via, ms });
                    }
                    // What is still out is younger: say how old now.
                    if sent_via == Via::Relay {
                        p.age_relay_probe(now_us);
                    }
                }
            }
            Envelope::Down { reason } => {
                if p.direct.is_some() {
                    p.detach(reason, false);
                    p.events.push_back(PathEvent::DirectDown {
                        reason,
                        remote: true,
                        why: "the peer gave it up",
                    });
                }
            }
        }
        Ok(events)
    }

    /// Run the paths' timers: probes, the direct path's keep-alive and
    /// timeout. A standalone acknowledgement that falls due is sent by
    /// [`Session::poll`].
    pub fn tick(&mut self, now_us: u64) {
        let Some(p) = self.paths.as_mut() else { return };
        if p.direct.is_some() {
            let (load, silence, progress) = p.direct_deadlines();
            let quiet_us = now_us.saturating_sub(p.last_direct_rx_us);
            let silent = quiet_us > us(silence.limit_ms);
            let stuck = progress.filter(|(since, d)| now_us.saturating_sub(*since) > us(d.limit_ms));
            if silent || stuck.is_some() {
                let (timer, deadline, elapsed_us) = match stuck {
                    Some((since, d)) if !silent => (DirectTimer::Progress, d, now_us.saturating_sub(since)),
                    _ => (DirectTimer::Silence, silence, quiet_us),
                };
                let timeout = DirectTimeout {
                    timer,
                    elapsed_ms: elapsed_us as f64 / 1000.0,
                    deadline,
                    load,
                };
                #[cfg(feature = "runtime")]
                tracing::info!(
                    timer = timer.name(),
                    elapsed_ms = timeout.elapsed_ms,
                    limit_ms = deadline.limit_ms,
                    floor_ms = deadline.floor_ms,
                    load_ms = deadline.load_ms,
                    ahead_bytes = deadline.ahead_bytes,
                    bytes_per_ms = deadline.bytes_per_ms,
                    rate_measured = load.bytes_per_ms.is_some(),
                    unacked_bytes = load.unacked_bytes,
                    rtt_ms = ?load.rtt_ms,
                    relay_bulk_sent = load.relay_bulk_sent,
                    relay_bulk_received = load.relay_bulk_received,
                    direct_bulk_received = load.direct_bulk_received,
                    "a direct path missed its deadline"
                );
                p.last_timeout = Some(timeout);
                p.detach(DownReason::Timeout, true);
                p.events.push_back(PathEvent::DirectDown {
                    reason: DownReason::Timeout,
                    remote: false,
                    why: match timer {
                        DirectTimer::Silence => "nothing came over it within DIRECT_TIMEOUT_MS, stretched by what it carried",
                        DirectTimer::Progress => {
                            "what it carried went unacknowledged while it made no progress within UNACKED_TIMEOUT_MS, stretched by what it carried"
                        }
                    },
                });
            } else if now_us >= p.next_direct_probe_us {
                p.next_direct_probe_us = now_us + DIRECT_PROBE_MS * 1000;
                let nonce = p.nonce();
                p.out_direct.push_back(Envelope::Probe { nonce });
            }
        }
        if p.opts.probe_relay && now_us >= p.next_relay_probe_us {
            p.next_relay_probe_us = now_us + RELAY_PROBE_MS * 1000;
            p.age_relay_probe(now_us);
            let nonce = p.nonce();
            p.out_relay.push_back(Envelope::Probe { nonce });
            p.unsent_relay_probes.insert(nonce, now_us);
        }
    }

    /// When [`Session::tick`] (or [`Session::poll`], for an acknowledgement)
    /// next has something to do, given the `room` there is now: an
    /// acknowledgement that could not go anyway is left out — waking for it
    /// would only spin until room comes, and whatever brings room sends it.
    pub fn next_deadline_us(&self, room: Room) -> Option<u64> {
        let p = self.paths.as_ref()?;
        let mut next = if p.path_room(room) {
            p.lanes.ack_due_ms().map(|ms| ms * 1000)
        } else {
            None
        };
        let mut take = |t: u64| next = Some(next.map_or(t, |n: u64| n.min(t)));
        if p.direct.is_some() {
            take(p.next_direct_probe_us);
            let (_, silence, progress) = p.direct_deadlines();
            take(p.last_direct_rx_us + us(silence.limit_ms) + 1);
            if let Some((since, d)) = progress {
                take(since + us(d.limit_ms) + 1);
            }
        }
        if p.opts.probe_relay {
            take(p.next_relay_probe_us);
        }
        next
    }
}

impl Paths {
    /// Whether the path new envelopes go on (the direct one when attached)
    /// can take one now. The hub path waits behind its own queued envelopes.
    fn path_room(&self, room: Room) -> bool {
        if self.direct.is_some() {
            room.direct
        } else {
            room.relay && self.out_relay.is_empty() && self.resend_relay.is_empty()
        }
    }

    /// The pace of `via`: the direct path's while one is attached, else the hub path's.
    fn pace(&mut self, via: Via) -> &mut Pace {
        match (via, self.direct_pace.as_mut()) {
            (Via::Direct, Some(pace)) => pace,
            _ => &mut self.relay_pace,
        }
    }

    /// What the direct path carries now, for its deadlines
    /// ([`direct_deadline`]).
    fn load(&self) -> DirectLoad {
        let heard = self.last_direct_rx_us.max(self.last_relay_rx_us);
        let recent = |at: Option<u64>| at.is_some_and(|at| heard.saturating_sub(at) <= BULK_RECENT_MS * 1000);
        let bytes_per_ms = self.deadline_rate.value(heard as f64 / 1000.0);
        // A whole hub window this side sent may still be on its way for as
        // long as the link takes to carry one — and no longer than
        // RELAY_BULK_AHEAD_MAX_MS.
        let window_ms = (BULK_RECENT_MS as f64)
            .max(f64::from(crate::flow::INITIAL_CREDIT) / bytes_per_ms.unwrap_or(ASSUMED_BYTES_PER_MS))
            .min(RELAY_BULK_AHEAD_MAX_MS as f64);
        let oldest_us = self.lanes.oldest_unacked_ms().map(|ms| ms * 1000);
        DirectLoad {
            rtt_ms: self.stats.direct_rtt_ms,
            unacked_bytes: self.lanes.unacked_bytes(),
            bytes_per_ms,
            relay_bulk_sent: matches!((oldest_us, self.relay_bulk_out_us), (Some(o), Some(b)) if o.saturating_sub(b) as f64 <= window_ms * 1000.0),
            relay_bulk_received: recent(self.bulk_in_relay_us),
            direct_bulk_received: recent(self.bulk_in_direct_us),
        }
    }

    /// The direct path's deadlines now: silence, counted from the last thing
    /// it brought; and, while frames sent on it wait for an acknowledgement,
    /// no progress, counted from (`since`, µs) the later of the oldest such
    /// frame leaving and the path's last progress. Counted from the frame
    /// alone, a backlog the link drains more slowly than that (the
    /// DataChannel's own buffer, or the peer's acknowledgement queued behind
    /// its own backlog) gave a healthy path up.
    fn direct_deadlines(&self) -> (DirectLoad, DirectDeadline, Option<(u64, DirectDeadline)>) {
        let load = self.load();
        let silence = direct_deadline(DirectTimer::Silence, &load);
        let progress = self.lanes.oldest_unacked_ms().map(|ms| {
            (
                (ms * 1000).max(self.last_direct_progress_us),
                direct_deadline(DirectTimer::Progress, &load),
            )
        });
        (load, silence, progress)
    }

    /// An acknowledgement came (on either path): progress on the direct path
    /// when it freed frames sent there, and a step of the deadlines' rate.
    fn acked(&mut self, ack: u64, now_us: u64) -> Result<(), PathError> {
        let before = self.lanes.unacked_bytes();
        let oldest_ms = self.lanes.oldest_unacked_ms();
        if self.lanes.on_ack(ack)? == 0 {
            return Ok(());
        }
        self.last_direct_progress_us = now_us;
        let now_ms = now_us as f64 / 1000.0;
        let left = self.lanes.unacked_bytes();
        self.deadline_rate.acked(
            before - left,
            oldest_ms.map_or(now_ms, |ms| ms as f64),
            left,
            now_ms,
            self.stats.direct_rtt_ms,
        );
        Ok(())
    }

    /// A message of `len` bytes came over `via`: bulk when it weighs
    /// [`RATE_SAMPLE_BYTES`] or more.
    fn heard_bulk(&mut self, via: Via, len: usize, now_us: u64) {
        self.deadline_rate.heard(via, len, now_us as f64 / 1000.0, self.stats.direct_rtt_ms);
        if len < RATE_SAMPLE_BYTES {
            return;
        }
        match via {
            Via::Relay => self.bulk_in_relay_us = Some(now_us),
            Via::Direct => self.bulk_in_direct_us = Some(now_us),
        }
    }

    /// This side sealed `len` bytes for the hub path.
    fn sent_relay(&mut self, len: usize, now_us: u64) {
        if len >= RATE_SAMPLE_BYTES {
            self.relay_bulk_out_us = Some(now_us);
        }
    }

    /// A new direct path: what was measured on the one before is not this
    /// one's.
    fn attached(&mut self) {
        self.deadline_rate.reset();
        self.bulk_in_direct_us = None;
    }

    fn nonce(&mut self) -> u64 {
        let n = self.next_nonce;
        self.next_nonce += 1;
        n
    }

    /// A hub probe still unanswered (or still waiting for credit to leave)
    /// says the hub path is at least that slow: note how long the oldest one
    /// has been out, and how long nothing has arrived on the hub path, as of
    /// `now_us` (whole milliseconds). Kept apart from the round trip, which
    /// only a probe's answer sets: the page says an old probe as "slow", and
    /// the two together tell a slow path, which keeps delivering, from one
    /// that is gone.
    fn age_relay_probe(&mut self, now_us: u64) {
        let sent = self.probes.values().filter(|(via, _)| *via == Via::Relay).map(|(_, at)| *at);
        let oldest = sent.chain(self.unsent_relay_probes.values().copied()).min();
        let whole_ms = |us: u64| (us as f64 / 1000.0).round();
        self.stats.relay_probe_age_ms = oldest.map(|at| whole_ms(now_us.saturating_sub(at)));
        self.stats.relay_quiet_ms = oldest.map(|_| whole_ms(now_us.saturating_sub(self.last_relay_rx_us)));
    }

    /// Remember when a probe left (and on which path).
    fn note_probe(&mut self, env: &Envelope, via: Via, now_us: u64) {
        if let Envelope::Probe { nonce } = env {
            if via == Via::Relay {
                self.unsent_relay_probes.remove(nonce);
            }
            let same = self.probes.iter().filter(|(_, (on, _))| *on == via).map(|(nonce, _)| *nonce);
            if same.clone().count() >= MAX_PROBES {
                if let Some(oldest) = same.min() {
                    self.probes.remove(&oldest);
                }
            }
            self.probes.insert(*nonce, (via, now_us));
        }
    }

    fn detach(&mut self, reason: DownReason, tell_peer: bool) {
        self.direct = None;
        self.out_direct.clear();
        self.probes.retain(|_, (via, _)| *via == Via::Relay);
        self.stats.downs += 1;
        // The hub path carries on at its own pace; one that never had a rate
        // starts from the direct path's.
        if let Some(direct) = self.direct_pace.take() {
            self.relay_pace.seed_rate(direct.rate_sample());
            self.relay_pace.resume();
        }
        // The resends go ahead of anything new (in order, after any from an
        // earlier fallback still waiting), behind the hub path's control —
        // the `DOWN` first of all.
        self.resend_relay.extend(self.lanes.take_unacked());
        if tell_peer {
            self.out_relay.push_front(Envelope::Down { reason });
        }
    }
}

fn data_of(frame: &MuxFrame) -> Option<(u32, usize)> {
    match frame {
        MuxFrame::Data { sid, data } => Some((*sid, data.len())),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
