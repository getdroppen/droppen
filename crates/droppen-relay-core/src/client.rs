//! A device's or an agent's connection to a relay: `GET /v1/connect` (§2.4).
//!
//! 1. relay → `challenge {nonce, relay, origin, version: 1}`;
//! 2. peer → `login {ticket, time_ms, sig}` within 10 s, the signature a
//!    `HubLogin` with the ticket's role (`RelayDevice`/`RelayAgent`), this
//!    relay's origin and the nonce, under the ticket's `sign_key`;
//! 3. relay → `welcome {relay, id, expires_ms}`, and a device `presence
//!    {machines}` (its ticket's machines, `online` when signed in here), then
//!    only changes;
//! 4. then binary frames — `OPEN`/`DATA`/`CREDIT`/`CLOSE`/`PING`/`PONG`
//!    only; any other critical frame closes the connection (4400 "not on a
//!    relay") — and `ticket {ticket}` renewals (→ `ticket_ok {expires_ms}`).
//!    The relay may send `goaway {retry_ms, reason}` and `error {code, message}`.
//!
//! Each inbound message is charged to the connection's buckets — the
//! ticket's `bytes_per_sec` (or the Hub's throttle) and `frames_per_sec`,
//! bursts of twice that; a throttled account's bytes also to the bucket all
//! its connections share — and the reader waits when they run dry. Outbound
//! has a 32 MiB budget; a peer that does not read is cut off (1013).
//!
//! **Logging.** Never a payload, never a ticket, never a signature: the most
//! a log line says about a frame is its type, `ch` and length.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::ws::{Message, WebSocket};
use futures_util::StreamExt;
use rand::RngCore;
use droppen_proto::frame::{Frame, FrameType, RawFrame, IGNORABLE_TYPES};
use droppen_proto::ticket::TicketRole;
use droppen_proto::wire::connect::{PeerToRelay, RelayToPeer};

use crate::config::hex;
use crate::conn::Outbound;
use crate::limit::ConnLimiter;
use crate::server::{ConnRate, Server, CLOSE_BUSY, CLOSE_RESTART};

/// Bytes queued towards one connection before it is cut off.
pub const OUTBOUND_BUDGET: usize = 32 * 1024 * 1024;
/// Frames a second before sign-in (and for control messages, ten each).
const FRAMES_PER_SEC: u64 = 1000;
const CONTROL_COST: u64 = 10;
/// The longest control message (a ticket is well under this).
const MAX_TEXT: usize = 16 * 1024;
/// Maximum time a reader may sleep for rate-limit backpressure before cutting
/// the connection off (prevents multi-minute/hour bucket debt stalls).
const MAX_RATE_WAIT: Duration = Duration::from_secs(30);
/// A connection relaying more than this, on average over a window, is logged.
const SUSTAINED_BYTES_PER_SEC: u64 = 2 * 1024 * 1024;
const SUSTAINED_WINDOW: Duration = Duration::from_secs(600);

pub async fn connection(server: Arc<Server>, socket: WebSocket) {
    let id = server.next_conn_id();
    let (out, rx, queued) = Outbound::new(OUTBOUND_BUDGET);
    let (sink, mut stream) = socket.split();
    let writer = crate::conn::spawn_writer(sink, rx, queued, server.shutdown.clone(), (CLOSE_RESTART, "the relay is restarting"));
    if server.draining() {
        out.text(&RelayToPeer::Error {
            code: "busy".into(),
            message: "the relay is shutting down".into(),
            retry_ms: Some(1000),
            server_time_ms: None,
        });
        out.close(CLOSE_BUSY, "the relay is shutting down");
        let _ = tokio::time::timeout(Duration::from_secs(2), writer).await;
        return;
    }
    // Just after a start: the Hub's replay of revocations first.
    server.wait_synced().await;
    let mut nonce = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    out.text(&RelayToPeer::Challenge {
        nonce: hex(&nonce),
        relay: server.config.id.clone(),
        origin: server.config.origin.clone(),
        version: 1,
    });
    let timing = server.config.timing;
    let opened = Instant::now();
    let mut last_inbound = Instant::now();
    let mut state = ConnState::new(Instant::now());
    let mut tick = tokio::time::interval(Duration::from_millis(500));
    let mut window_start = Instant::now();
    let mut window_bytes = 0u64;
    loop {
        let message = tokio::select! {
            m = stream.next() => m,
            _ = tick.tick() => {
                if last_inbound.elapsed() > timing.silence {
                    out.close(4002, "no heartbeat");
                    break;
                }
                if state.signed.is_none() && opened.elapsed() > timing.login_timeout {
                    out.close(crate::server::CLOSE_DENIED, "sign in first");
                    break;
                }
                if let Some((_, _, current)) = &state.signed {
                    if let Err((code, reason)) = server.still_valid_expires(current.expires_ms.load(Ordering::Relaxed)) {
                        out.text(&RelayToPeer::Error {
                            code: "expired".into(),
                            message: reason.into(),
                            retry_ms: None,
                            server_time_ms: None,
                        });
                        out.close(code, reason);
                        break;
                    }
                }
                if window_start.elapsed() >= SUSTAINED_WINDOW {
                    let secs = window_start.elapsed().as_secs().max(1);
                    if window_bytes / secs > SUSTAINED_BYTES_PER_SEC {
                        if let Some((_, account, _)) = &state.signed {
                            tracing::warn!(conn = id, %account, mib_per_s = window_bytes / secs / (1024 * 1024), "a connection relayed more than 2 MiB/s for ten minutes");
                        }
                    }
                    window_start = Instant::now();
                    window_bytes = 0;
                }
                if out.is_closed() {
                    break;
                }
                continue;
            }
            () = server.shutdown.cancelled() => {
                out.close(CLOSE_RESTART, "the relay is restarting");
                break;
            }
        };
        let Some(Ok(message)) = message else { break };
        last_inbound = Instant::now();
        // Reject oversized control messages before charging buckets or sleeping.
        if let Message::Text(ref text) = message {
            if text.len() > MAX_TEXT {
                out.close(1009, "control message too large");
                break;
            }
        }
        if let Some((_, _, current)) = &state.signed {
            let now_rate = current.rate.load(Ordering::Relaxed);
            let now_frames = current.frames.load(Ordering::Relaxed);
            if now_rate != state.rate || now_frames != state.frames {
                state.rate = now_rate;
                state.frames = now_frames;
                state.limiter.set_rates(state.rate, state.frames, last_inbound);
            }
        }
        let (len, cost) = match &message {
            Message::Binary(b) => (b.len(), 1),
            Message::Text(t) => (t.len(), CONTROL_COST),
            _ => (0, 1),
        };
        window_bytes += len as u64;
        let now = Instant::now();
        let mut wait = state.limiter.charge(len, cost, now);
        if let Some((_, account, current)) = &state.signed {
            if current.throttled.load(Ordering::Relaxed) {
                wait = wait.max(server.charge_account(account, state.rate, len, now));
            }
        }
        if wait > MAX_RATE_WAIT {
            out.close(crate::server::CLOSE_LIMIT, "rate limit exceeded");
            break;
        }
        if !wait.is_zero() {
            let sleep = tokio::time::sleep(wait);
            tokio::pin!(sleep);
            let mut keep_waiting = true;
            while keep_waiting {
                tokio::select! {
                    () = &mut sleep => break,
                    _ = tick.tick() => {
                        if last_inbound.elapsed() > timing.silence {
                            out.close(4002, "no heartbeat");
                            keep_waiting = false;
                        } else if state.signed.is_none() && opened.elapsed() > timing.login_timeout {
                            out.close(crate::server::CLOSE_DENIED, "sign in first");
                            keep_waiting = false;
                        } else if let Some((_, _, current)) = &state.signed {
                            if let Err((code, reason)) = server.still_valid_expires(current.expires_ms.load(Ordering::Relaxed)) {
                                out.text(&RelayToPeer::Error {
                                    code: "expired".into(),
                                    message: reason.into(),
                                    retry_ms: None,
                                    server_time_ms: None,
                                });
                                out.close(code, reason);
                                keep_waiting = false;
                            } else if out.is_closed() {
                                keep_waiting = false;
                            }
                        } else if out.is_closed() {
                            keep_waiting = false;
                        }
                    }
                    () = server.shutdown.cancelled() => {
                        out.close(CLOSE_RESTART, "the relay is restarting");
                        keep_waiting = false;
                    }
                }
            }
            if !keep_waiting {
                break;
            }
        }
        let keep = match message {
            Message::Text(text) => state.on_text(&server, id, &out, &nonce, text.as_str()),
            Message::Binary(bytes) => match &state.signed {
                Some((role, _, current)) => on_binary(&server, id, &out, *role, bytes, &current.account_meter),
                None => {
                    out.close(crate::server::CLOSE_DENIED, "sign in first");
                    false
                }
            },
            Message::Close(_) => false,
            Message::Ping(_) | Message::Pong(_) => true,
        };
        if !keep {
            break;
        }
    }
    if let Some((role, account, _)) = &state.signed {
        tracing::info!(conn = id, %account, kind = if *role == TicketRole::Agent { "agent" } else { "device" }, "signed out");
        server.unregister(id);
    }
    drop(out);
    let mut writer = writer;
    if tokio::time::timeout(Duration::from_secs(2), &mut writer).await.is_err() {
        writer.abort();
    }
}

/// Sign-in and per-connection rate-limit state for a single WebSocket connection.
///
/// Lives for the duration of [`connection`]: created before sign-in with
/// pre-login defaults, populated on a successful `login`, and re-synced on each
/// inbound message from this connection's [`ConnRate`], which the Hub's
/// throttle and ticket renewals write.
struct ConnState {
    /// `None` before a successful `login`; `Some((role, account, current))`
    /// once signed in, where `role` is the ticket's role (agent or device),
    /// `account` is the owning account ID, and `current` holds this
    /// connection's atomic rate, frame-rate, throttle, and expiry handles
    /// (written by the Hub's throttle and ticket renewals), plus a handle to
    /// the account's byte meter, which relayed data counts into.
    signed: Option<(TicketRole, String, ConnRate)>,
    /// Active per-connection byte rate limit in bytes per second. Starts at
    /// 4 MiB/s before sign-in; on sign-in it is the ticket's `bytes_per_sec`,
    /// or the Hub's throttle while the Hub throttles the account; re-read from
    /// `signed`'s [`ConnRate`] on each inbound message, so a throttle change or
    /// a renewal takes effect there.
    rate: u64,
    /// Active per-connection frame rate limit in frames per second. Starts at
    /// [`FRAMES_PER_SEC`] before sign-in; on sign-in it is the ticket's
    /// `frames_per_sec`; re-read from `signed`'s [`ConnRate`] on each inbound
    /// message alongside `rate`, so a ticket renewal takes effect there.
    frames: u64,
    /// Per-connection byte and frame token buckets enforcing `rate` and
    /// `frames`. Layered independently of account-wide throttling
    /// ([`Server::charge_account`]), which is charged in addition while the
    /// account is throttled.
    limiter: ConnLimiter,
}

impl ConnState {
    fn new(now: Instant) -> Self {
        let rate = 4 * 1024 * 1024u64;
        let frames = FRAMES_PER_SEC;
        Self {
            signed: None,
            rate,
            frames,
            limiter: ConnLimiter::new(rate, frames, now),
        }
    }

    fn on_text(&mut self, server: &Server, id: u64, out: &Outbound, nonce: &[u8; 32], text: &str) -> bool {
        let fail_with = |code: u16, what: &str, message: &str, server_time_ms: Option<u64>| {
            out.text(&RelayToPeer::Error {
                code: what.into(),
                message: message.into(),
                retry_ms: None,
                server_time_ms,
            });
            out.close(code, message);
            false
        };
        let fail = |code: u16, what: &str, message: &str| fail_with(code, what, message, None);
        let Ok(message) = serde_json::from_str::<PeerToRelay>(text) else {
            return fail(4400, "bad_message", "not a message this relay understands");
        };
        match (self.signed.as_ref(), message) {
            (None, PeerToRelay::Login { ticket, time_ms, sig }) => {
                let ticket = match server.admit(&ticket, time_ms, &sig, *nonce) {
                    Ok(t) => t,
                    Err(refusal) => {
                        let close = refusal.close_code();
                        let code = refusal.error_code();
                        let reason = refusal.reason();
                        tracing::info!(conn = id, close, code, reason, "a sign-in refused");
                        return fail_with(close, code, reason, refusal.server_time_ms());
                    }
                };
                let current = match server.register(id, &ticket, out.clone()) {
                    Ok(rate) => rate,
                    Err((code, reason)) => return fail(code, "limit", reason),
                };
                self.rate = current.rate.load(Ordering::Relaxed);
                self.frames = current.frames.load(Ordering::Relaxed);
                self.limiter = ConnLimiter::new(self.rate, self.frames, Instant::now());
                out.text(&RelayToPeer::Welcome {
                    relay: server.config.id.clone(),
                    id: ticket.id.clone(),
                    expires_ms: ticket.expires_ms,
                });
                server.presence_snapshot(id);
                tracing::info!(conn = id, account = %ticket.account, id = %ticket.id, kind = if ticket.role == TicketRole::Agent { "agent" } else { "device" }, "signed in");
                self.signed = Some((ticket.role, ticket.account, current));
                true
            }
            (Some(_), PeerToRelay::Ticket { ticket }) => {
                let ticket = match server.check_ticket(&ticket) {
                    Ok(t) => t,
                    Err(error) => {
                        out.text(&RelayToPeer::Error {
                            code: "bad_ticket".into(),
                            message: error.to_string(),
                            retry_ms: None,
                            server_time_ms: None,
                        });
                        return true;
                    }
                };
                match server.renew(id, &ticket) {
                    Ok(expires_ms) => {
                        out.text(&RelayToPeer::TicketOk { expires_ms });
                        true
                    }
                    Err((code, reason)) => fail(code, "denied", reason),
                }
            }
            (None, _) => fail(crate::server::CLOSE_DENIED, "sign_in_first", "sign in first"),
            (Some(_), PeerToRelay::Login { .. }) => fail(4400, "unexpected", "already signed in"),
        }
    }
}

fn on_binary(
    server: &Server,
    id: u64,
    out: &Outbound,
    role: TicketRole,
    bytes: axum::body::Bytes,
    account_meter: &std::sync::atomic::AtomicU64,
) -> bool {
    let fail = |code: u16, message: &str| {
        out.close(code, message);
        false
    };
    // Zero-copy fast path for `TYPE_DATA` frames: validate the 7-byte header
    // (`[type u8][ch u32][len u16]`) directly and forward with an in-place
    // 4-byte channel rewrite outside `Server::inner`, avoiding decoding +
    // re-encoding up to 64 KiB per frame.
    if bytes.len() >= droppen_proto::frame::HEADER_LEN && bytes[0] == FrameType::Data as u8 {
        let ch = u32::from_be_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
        let len = usize::from(u16::from_be_bytes([bytes[5], bytes[6]]));
        if len > droppen_proto::frame::MAX_PAYLOAD_LEN || bytes.len() != droppen_proto::frame::HEADER_LEN + len {
            return fail(4400, "one whole frame per binary message");
        }
        tracing::trace!(conn = id, ty = FrameType::Data as u8, ch, len, "frame in");
        server.data_raw(id, ch, bytes.into(), account_meter);
        return true;
    }
    let raw = match RawFrame::decode(&bytes) {
        Ok(raw) => raw,
        Err(_) => return fail(4400, "one whole frame per binary message"),
    };
    let (ty, ch, len) = (raw.ty, raw.ch, raw.payload.len());
    tracing::trace!(conn = id, ty, ch, len, "frame in");
    match FrameType::from_u8(ty) {
        Some(FrameType::Open | FrameType::Data | FrameType::Credit | FrameType::Close | FrameType::Ping | FrameType::Pong) => {}
        Some(_) => return fail(4400, "not on a relay"),
        None if ty >= IGNORABLE_TYPES => return true,
        None => return fail(4400, "a malformed or unknown critical frame"),
    }
    let Ok(frame) = Frame::from_raw(raw) else {
        return fail(4400, "a malformed frame");
    };
    match frame {
        Frame::Ping { nonce } => {
            out.frame(&Frame::Pong { nonce });
        }
        Frame::Pong { .. } => {}
        Frame::Open { ch, peer } => {
            if role == TicketRole::Agent {
                out.frame(&Frame::Close {
                    ch,
                    code: crate::route::CLOSE_PROTOCOL,
                    reason: "agents do not open channels".into(),
                });
            } else {
                server.open(id, ch, &peer);
            }
        }
        Frame::Data { ch, payload } => server.data(id, ch, payload),
        Frame::Credit { ch, bytes } => server.credit(id, ch, bytes),
        Frame::Close { ch, code, reason } => server.close(id, ch, code, reason),
        _ => {}
    }
    true
}
