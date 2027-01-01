//! Per-relay connection loop: reconnecting with backoff (including ticket
//! revocation and clock-skew handling), signing in to a relay, and forwarding
//! channel frames and ticket updates until the session ends.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use droppen_base::text::{hex, unhex32};
use droppen_base::time::now_ms_u64;
use droppen_proto::clock_skew::{ClockJumpDetector, ClockSkewBackoff};
use droppen_proto::frame::Frame;
use droppen_proto::sig::{HubLogin, LoginRole};
use droppen_proto::wire::connect::PeerToRelay;
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::Message;
use tokio_util::sync::CancellationToken;

use crate::hub::{self, Backoff, Peer, WireText, HEARTBEAT, SILENCE};
use crate::link::{drop_ended, drop_removed, expire_pending, Pending, Routes, Shared};

use super::{connect, Event, RelayErr, CLOSE_REVOKED};
#[cfg(doc)]
use super::{insecure, Manager};

/// Where a relay connection goes: the relay's origin, and whether local
/// testing allows loopback ([`insecure`]).
pub(super) struct Target {
    pub(super) origin: String,
    pub(super) insecure: bool,
}

/// One relay, for as long as it is wanted: sign in, serve channels,
/// reconnect with jittered backoff.
pub(super) async fn run(
    shared: Arc<Shared>,
    id: String,
    generation: u64,
    target: Target,
    mut ticket: watch::Receiver<Option<(String, u64)>>,
    cancel: CancellationToken,
    channels: Arc<AtomicUsize>,
    events: mpsc::UnboundedSender<Event>,
) {
    let _skew_guard = shared.relay_skew_guard(&id);
    let mut backoff = Backoff::new(hub::BACKOFF_MIN, hub::BACKOFF_MAX, hub::STABLE);
    let mut skew_backoff = ClockSkewBackoff::new();
    let mut detector = ClockJumpDetector::with_clock(shared.dual_clock.clone());
    let link = RelayLink {
        shared: &shared,
        id: &id,
        generation,
        target: &target,
        channels: &channels,
        events: &events,
    };
    loop {
        let started = Instant::now();
        let current = ticket.borrow().clone();
        match current {
            Some((text, expires)) if expires > now_ms_u64() => {
                let result = tokio::select! {
                    r = link.session(&text, &mut ticket) => r,
                    () = cancel.cancelled() => return,
                };
                let _ = events.send(Event::Attached(id.clone(), generation, false));
                channels.store(0, Ordering::Relaxed);
                match result {
                    Ok(()) => {
                        skew_backoff.reset();
                        tracing::info!(relay = %id, "relay connection closed; reconnecting");
                    }
                    Err(RelayErr::Revoked) => {
                        skew_backoff.reset();
                        // Not with this ticket again: wait for the one the
                        // manager asks for (it drops this one first).
                        tracing::info!(relay = %id, "relay connection refused as revoked; waiting for a fresh ticket");
                        let _ = events.send(Event::Revoked(id.clone(), generation));
                        tokio::select! {
                            r = ticket.changed() => if r.is_err() { return },
                            () = cancel.cancelled() => return,
                        }
                        continue;
                    }
                    Err(RelayErr::ClockSkew { message, server_time_ms }) => {
                        let (local_ms, role) = (now_ms_u64(), format!("relay:{id}"));
                        shared.set_relay_clock_skew(&id, local_ms, server_time_ms);
                        let refusal = crate::clock_skew::SkewRefusal { role: &role, local_ms, server_time_ms, message: &message };
                        if crate::clock_skew::wait_after_clock_skew(refusal, &mut skew_backoff, &mut detector, &cancel).await
                            == crate::clock_skew::WaitOutcome::Cancelled
                        {
                            return;
                        }
                        continue;
                    }
                    Err(RelayErr::Other(error)) => tracing::warn!(relay = %id, %error, "relay connection failed; reconnecting"),
                }
            }
            _ => {
                // No ticket, or it ran out: wait for the manager to bring one.
                tokio::select! {
                    r = ticket.changed() => if r.is_err() { return },
                    () = cancel.cancelled() => return,
                }
                continue;
            }
        }
        let wait = backoff.after(started.elapsed());
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            () = cancel.cancelled() => return,
        }
    }
}

/// Borrowed context fixed across reconnects for one relay task ([`run`]).
#[derive(Clone, Copy)]
struct RelayLink<'a> {
    /// Agent-wide state shared with the hub link and channel handlers.
    shared: &'a Arc<Shared>,
    /// Relay id from `relay_set`, used in logs, skew state, and [`Event`].
    id: &'a str,
    /// Generation from [`Manager::reconcile`], echoed in [`Event::Attached`]
    /// and [`Event::Revoked`].
    generation: u64,
    /// Relay dial target fixed for this connection generation.
    target: &'a Target,
    /// Open channel count; updated by [`Self::session`], reset to 0 by [`run`]
    /// when a session ends, and read by [`Manager::reconcile`] before leaving.
    channels: &'a Arc<AtomicUsize>,
    /// Mailbox to [`Manager`] for [`Event::Attached`] and [`Event::Revoked`].
    events: &'a mpsc::UnboundedSender<Event>,
}

impl RelayLink<'_> {
    /// One signed-in connection to a relay, until it ends.
    async fn session(&self, ticket: &str, tickets: &mut watch::Receiver<Option<(String, u64)>>) -> Result<(), RelayErr> {
        let RelayLink { shared, id, generation, target, channels, events } = *self;
        // This device's identity key was renewed and the link has not restarted
        // with the new one yet: no sign-in with the retired key
        // (`docs/host-identity-rotation.md` §3.8).
        if super::rotation::renewed_away(&shared.state.lock().expect("agent state"), &shared.identity) {
            return Err("waiting for this device's renewed identity key".into());
        }
        // A staged key is kept and the hub link has not shown the key in use is
        // still current: this computer's chain may be stale (§3.5).
        if !super::rotation::device_role_may_sign_in(shared) {
            return Err("waiting for the hub link to sign in (an identity key renewal is staged)".into());
        }
        let (origin, insecure) = (target.origin.as_str(), target.insecure);
        let socket = tokio::time::timeout(hub::STEP, connect(origin, insecure))
            .await
            .map_err(|_| format!("{origin}: timed out"))??;
        let (mut sink, mut source) = socket.split();
        let challenge = hub::read_json(&mut source, Peer::Relay).await?;
        let nonce = challenge["nonce"]
            .as_str()
            .and_then(unhex32)
            .ok_or("the relay's challenge has no nonce")?;
        let (account, machine) = {
            let st = shared.state.lock().expect("agent state");
            (st.account.clone(), st.machine.clone())
        };
        let time_ms = now_ms_u64();
        let sig = HubLogin {
            role: LoginRole::RelayAgent,
            account: account.clone(),
            id: machine.clone(),
            hub: origin.to_string(),
            nonce,
            time_ms,
        }
        .sign(shared.identity.signing_key())
        .map_err(|e| e.to_string())?;
        let login = PeerToRelay::Login {
            ticket: ticket.to_string(),
            time_ms,
            sig: hex(&sig),
        };
        let login = serde_json::to_value(&login).map_err(|e| e.to_string())?;
        sink.send(Message::Text(crate::aggregator::traffic::relay_value(login).to_string().into()))
        .await
        .map_err(|e| e.to_string())?;
        let welcome = match hub::read_json(&mut source, Peer::Relay).await {
            Ok(v) => v,
            Err(e) if e.starts_with(&format!("the relay closed the connection: {CLOSE_REVOKED} ")) => return Err(RelayErr::Revoked),
            Err(e) => return Err(RelayErr::Other(e)),
        };
        if welcome["t"] != "welcome" {
            if welcome["t"] == "error" && welcome["code"] == "clock_skew" {
                return Err(RelayErr::ClockSkew {
                    message: welcome["message"].as_str().unwrap_or_default().to_string(),
                    server_time_ms: crate::clock_skew::parse_server_time_ms(&welcome),
                });
            }
            if welcome["message"] == "revoked" {
                return Err(RelayErr::Revoked);
            }
            return Err(RelayErr::Other(format!("the relay refused the sign-in: {}", welcome["message"])));
        }
        tracing::info!(relay = %id, %origin, "signed in on a relay");
        shared.clear_relay_clock_skew(id);
        let _ = events.send(Event::Attached(id.to_string(), generation, true));
        tickets.mark_unchanged();

        let (frames_tx, frames_rx) = mpsc::unbounded_channel::<Frame>();
        let (text_tx, text_rx) = mpsc::unbounded_channel::<String>();
        let writer = hub::spawn_writer(sink, frames_rx, text_rx, HEARTBEAT, crate::aggregator::traffic::relay_out);
        let mut chain = shared.chain_version.subscribe();
        let mut routes: Routes = HashMap::new();
        let mut pending = Pending::new();
        let mut last_heard = Instant::now();
        let mut check = tokio::time::interval(Duration::from_secs(5));
        // Entries a hello teaches are acted on as from the hub; mail they free is
        // acknowledged on the hub's link when it is up.
        let hub_text = || {
            shared
                .hub_text
                .lock()
                .expect("hub text")
                .clone()
                .unwrap_or_else(|| mpsc::unbounded_channel().0)
        };
        let result = loop {
            tokio::select! {
                m = source.next() => {
                    let message = match m {
                        Some(Ok(m)) => m,
                        Some(Err(e)) => break Err(RelayErr::Other(e.to_string())),
                        None => break Ok(()),
                    };
                    last_heard = Instant::now();
                    match message {
                        Message::Binary(bytes) => {
                            let Ok(frame) = Frame::decode(&bytes) else { continue };
                            if matches!(frame, Frame::Pong { .. } | Frame::Ping { .. }) {
                                continue;
                            }
                            shared.on_channel_frame(frame, &mut routes, &mut pending, &frames_tx, &hub_text());
                            channels.store(routes.len(), Ordering::Relaxed);
                        }
                        Message::Text(text) => {
                            let Ok(v) = serde_json::from_str::<Value>(crate::aggregator::traffic::relay_in(text.as_str())) else { continue };
                            match v["t"].as_str() {
                                Some("goaway") => tracing::info!(relay = %id, reason = %v["reason"], "the relay is draining"),
                                Some("error") => tracing::warn!(
                                    relay = %id, code = %v["code"], message = %v["message"],
                                    "the relay reported an error"
                                ),
                                _ => {}
                            }
                        }
                        Message::Close(frame) => {
                            let code = frame.as_ref().map(|f| u16::from(f.code));
                            if code == Some(CLOSE_REVOKED) {
                                break Err(RelayErr::Revoked);
                            }
                            break Err(RelayErr::Other(format!("closed ({code:?})")));
                        }
                        _ => {}
                    }
                }
                r = tickets.changed() => {
                    if r.is_err() {
                        break Ok(());
                    }
                    let next = tickets.borrow_and_update().clone();
                    if let Some((t, _)) = next {
                        let _ = text_tx.send(PeerToRelay::Ticket { ticket: t }.text());
                    }
                }
                r = chain.changed() => {
                    if r.is_ok() {
                        drop_removed(shared, &mut routes, &frames_tx);
                        channels.store(routes.len(), Ordering::Relaxed);
                    }
                }
                _ = check.tick() => {
                    if last_heard.elapsed() > SILENCE {
                        break Err("the relay went silent".into());
                    }
                    if writer.is_finished() {
                        break Err("the connection's writer stopped".into());
                    }
                    expire_pending(&mut pending, &frames_tx, Instant::now());
                    drop_ended(&mut routes);
                    channels.store(routes.len(), Ordering::Relaxed);
                }
            }
        };
        routes.clear();
        drop(frames_tx);
        drop(text_tx);
        writer.abort();
        result
    }
}
