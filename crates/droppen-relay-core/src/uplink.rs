//! The relay's control link to the Hub: `wss://<hub>/v1/relay` (§2.5, §2.10).
//!
//! The relay signs in with its key (`login`); a relay the Hub does not know
//! registers with its token on the same connection (`register`), the Hub
//! checking that it answers at its origin first. A sign-in the Hub refuses
//! for good — the key is not the pinned one, the relay was retired, there is
//! no token to register with — stops the relay with the reason: it never
//! quietly becomes another relay.
//!
//! Signed in, the relay first tells the Hub where it is and which release it
//! is (`meta`, below), then sends `health` every 20 s and its usage reports
//! ([`crate::meter`]) until each is acknowledged, and takes the Hub's
//! `keys`, `revoke` (scoped to one ticket role when the Hub says so: the
//! relay names `revoke-role/1` in its sign-in), `throttle` and `drain`; on
//! every sign-in the Hub replays
//! the revocations still in force (`revoke` each, then `replayed`) and its
//! whole throttle table (`throttles`). The link reconnects with
//! jittered backoff; while it is down the relay keeps working — tickets
//! verify offline — and established connections outlive their tickets for up
//! to two hours ([`crate::server::Server::in_outage`]).
//!
//! # `meta`: the origin and the version
//!
//! `register` is the one place a relay names its origin to the Hub, and after
//! it the Hub's directory is what tells devices and agents where to dial. So
//! on every sign-in, `welcome` and `registered` alike, the relay sends
//! `meta {origin: DROPPEN_RELAY_ORIGIN, version}`. An origin the Hub already
//! has changes nothing. A different one is a move: the Hub fetches
//! `GET <origin>/v1/relay-id` there, checks the proof against the key it
//! pinned, and only then updates the directory. If the proof fails it answers
//! `error {code: "origin_proof"}` and keeps the old origin; the link stays up
//! (`on_message` warns and goes on). The relay does not wait for an answer,
//! so a Hub from before `meta`, one that ignores it or answers it with an
//! `error`, costs nothing.
//!
//! The `version` is [`VERSION`]: the release, which the Hub shows next to the
//! relay.
//!
//! ## Moving a relay to a new origin
//!
//! The order matters, because a relay refuses a sign-in that names any origin
//! but its own (4401):
//!
//! 1. Make the **new** origin reach the relay (DNS and TLS) while the old one
//!    still does. The Hub proves the new origin before it moves, and clients
//!    are still on the old one.
//! 2. Set `DROPPEN_RELAY_ORIGIN` to the new origin and restart the relay. On
//!    its sign-in it sends `meta`; the Hub proves the origin and moves the
//!    relay in its directory, and devices and agents get the new origin from
//!    the directory the next time they fetch it.
//! 3. Once nothing dials the old origin any more, drop it.
//!
//! There is a blip between 2 and the clients' refetch: the relay refuses
//! sign-ins that name the old origin, so a client still holding it is refused
//! until it fetches the directory again. If the Hub could not prove the new
//! origin (the warning "the Hub kept this relay's old origin"), the blip does
//! not end: fix the new origin's route, or set the old origin back, and
//! restart.

use std::sync::Arc;
use std::time::{Duration, Instant};

use droppen_proto::clock_skew::{
    format_skew_hint, skew_ms, ClockJumpDetector, ClockSkewBackoff, DualClock, SystemDualClock, JUMP_POLL_INTERVAL,
};
use droppen_proto::sig::{HubLogin, LoginRole};
use droppen_proto::ticket::TicketRole;
use droppen_proto::wire::relay::RelayToHub;
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use rand::Rng;
use serde_json::Value;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::config::{hex, unhex, Config};
use crate::server::{now_ms, Server};

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;
pub type Sink = SplitSink<Ws, Message>;
pub type Source = SplitStream<Ws>;

const STEP: Duration = Duration::from_secs(20);
/// How often the relay sends a WebSocket ping to detect a half-open Hub link.
const HEARTBEAT: Duration = Duration::from_secs(20);
/// How long the Hub may stay silent before the control link reconnects and
/// enters the outage grace window (`Server::in_outage`).
const SILENCE: Duration = Duration::from_secs(60);
/// What this relay takes from the Hub beyond the first control link,
/// named in its `login` and `register` (`features`): `revoke-role/1`, a
/// `revoke` scoped to one ticket role (`role: "device" | "agent"`). A Hub
/// sends a scoped revocation only to a relay that names it.
pub const FEATURE_REVOKE_ROLE: &str = "revoke-role/1";
const BACKOFF_MIN: Duration = Duration::from_millis(500);
/// How long a stopping relay's control link waits to send what is queued
/// for the Hub and for the Hub's close.
const CLOSE_WAIT: Duration = Duration::from_secs(2);
/// The release this relay is, as the Hub's directory shows it: the server
/// package's version, which `droppen-server --version` reports. Not this
/// crate's own `CARGO_PKG_VERSION`, which is its `0.1.0` whatever the release
/// (`build.rs`). Named in `login`, `register`, `health` and `meta`.
pub const VERSION: &str = env!("DROPPEN_RELAY_RELEASE_VERSION");

/// Why the link ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ended {
    /// Try again (the network, a Hub restart).
    Retry(String),
    /// The Hub refused the sign-in because this relay's clock is out of sync.
    ClockSkew { message: String, server_time_ms: Option<u64> },
    /// Stop the relay: the Hub refused it for good, or it was retired.
    Fatal(String),
}

/// Wait for `wait` during clock-skew backoff, interrupting immediately if the
/// system clock jumps (resetting `backoff`) or `cancel` fires.
async fn wait_clock_skew<C: DualClock>(
    wait: Duration,
    backoff: &mut ClockSkewBackoff,
    detector: &mut ClockJumpDetector<C>,
    cancel: &tokio_util::sync::CancellationToken,
) -> bool {
    let start = tokio::time::Instant::now();
    let deadline = start + wait;
    let mut poll = tokio::time::interval_at(start + JUMP_POLL_INTERVAL, JUMP_POLL_INTERVAL);
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = tokio::time::sleep_until(deadline) => return true,
            _ = poll.tick() => {
                if detector.check() {
                    backoff.reset();
                    tracing::info!("system clock jump detected during relay uplink clock-skew backoff; retrying immediately");
                    return true;
                }
            }
            () = cancel.cancelled() => return false,
        }
    }
}

/// Keep the control link up until a fatal refusal (the reason) or until it
/// is stopped: a link that is up then sends what is queued for the Hub (a
/// stopping relay's `draining`) and closes, waiting for the Hub's close at
/// most [`CLOSE_WAIT`].
pub async fn run(server: Arc<Server>) -> String {
    run_with_clock(server, Arc::new(SystemDualClock)).await
}

pub(crate) async fn run_with_clock<C: DualClock>(server: Arc<Server>, clock: C) -> String {
    let mut backoff = BACKOFF_MIN;
    let mut skew_backoff = ClockSkewBackoff::new();
    let mut detector = ClockJumpDetector::with_clock(clock);
    loop {
        let started = Instant::now();
        let (ended, signed_in) = session(&server).await;
        server.set_link(None);
        if signed_in {
            skew_backoff.reset();
        }
        match ended {
            Ended::Fatal(reason) => return reason,
            Ended::ClockSkew { message, server_time_ms } => {
                let local_ms = now_ms();
                let wait = skew_backoff.next_delay();
                let hint = format_skew_hint(local_ms, server_time_ms);
                tracing::error!(
                    local_ms,
                    ?server_time_ms,
                    skew_ms = ?server_time_ms.map(|s| skew_ms(local_ms, s)),
                    ?wait,
                    %message,
                    "the Hub refused relay sign-in due to clock skew: {hint}"
                );
                detector.reanchor();
                if !wait_clock_skew(wait, &mut skew_backoff, &mut detector, &server.hub_link).await {
                    return "shutting down".into();
                }
                continue;
            }
            Ended::Retry(why) => tracing::warn!(%why, "the Hub's control link went down; reconnecting"),
        }
        if started.elapsed() > Duration::from_secs(60) {
            backoff = BACKOFF_MIN;
        }
        let wait = rand::thread_rng().gen_range(Duration::ZERO..=backoff);
        backoff = (backoff * 2).min(server.config.timing.uplink_backoff_max.max(BACKOFF_MIN));
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            () = server.hub_link.cancelled() => return "shutting down".into(),
        }
    }
}

async fn next_json(source: &mut Source) -> Result<Value, Ended> {
    loop {
        match tokio::time::timeout(STEP, source.next()).await {
            Ok(Some(Ok(Message::Text(t)))) => return serde_json::from_str(crate::traffic::got(t.as_str())).map_err(|e| Ended::Retry(e.to_string())),
            Ok(Some(Ok(Message::Close(frame)))) => {
                return Err(Ended::Retry(format!(
                    "closed: {}",
                    frame.map(|f| f.reason.to_string()).unwrap_or_default()
                )))
            }
            Ok(Some(Ok(_))) => continue,
            Ok(Some(Err(e))) => return Err(Ended::Retry(e.to_string())),
            Ok(None) => return Err(Ended::Retry("closed".into())),
            Err(_) => return Err(Ended::Retry("the Hub did not answer in time".into())),
        }
    }
}

/// Sending on the control link.
trait LinkSinkExt {
    /// Send `text` to the Hub. A Hub that has not taken it within [`STEP`]
    /// stopped reading: the link ends as a closed one does, rather than hold
    /// up all else it does, a stop among them.
    async fn send_text(&mut self, text: String) -> Result<(), Ended>;

    /// Send `message`, as [`LinkSinkExt::send_text`] does.
    async fn send_message(&mut self, message: &RelayToHub) -> Result<(), Ended>;
}

impl LinkSinkExt for Sink {
    async fn send_text(&mut self, text: String) -> Result<(), Ended> {
        match tokio::time::timeout(STEP, self.send(Message::Text(crate::traffic::sent(text).into()))).await {
            Ok(sent) => sent.map_err(|e| Ended::Retry(e.to_string())),
            Err(_) => Err(Ended::Retry("the Hub did not take a message in time".into())),
        }
    }

    async fn send_message(&mut self, message: &RelayToHub) -> Result<(), Ended> {
        self.send_text(serde_json::to_string(message).expect("relay messages serialize")).await
    }
}

/// The signature of a relay sign-in: `HubLogin {role: Relay, account: "",
/// id, hub, nonce, time}` under `key`.
fn login_sig(key: &ed25519_dalek::SigningKey, id: &str, hub: &str, nonce: [u8; 32], time_ms: u64) -> String {
    let sig = HubLogin {
        role: LoginRole::Relay,
        account: String::new(),
        id: id.into(),
        hub: hub.into(),
        nonce,
        time_ms,
    }
    .sign(key)
    .expect("a relay login encodes");
    hex(&sig)
}

/// The TLS provider for the link to the Hub (aws-lc-rs). Idempotent.
pub fn tls_provider() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

/// Dial the Hub and read its challenge: the socket and the nonce.
pub async fn dial(config: &Config) -> Result<(Sink, Source, [u8; 32]), Ended> {
    tls_provider();
    let hub = config.hub.as_deref().ok_or_else(|| Ended::Fatal("no DROPPEN_RELAY_HUB".into()))?;
    let url = format!("{hub}/v1/relay");
    let (socket, _) = tokio::time::timeout(STEP, tokio_tungstenite::connect_async(url.as_str()))
        .await
        .map_err(|_| Ended::Retry(format!("{url}: timed out")))?
        .map_err(|e| Ended::Retry(format!("{url}: {e}")))?;
    let (sink, mut source) = socket.split();
    let challenge = next_json(&mut source).await?;
    if challenge["t"] != "challenge" {
        return Err(Ended::Retry(format!("no challenge from the Hub: {}", challenge["t"])));
    }
    if challenge["hub"].as_str() != Some(hub) {
        return Err(Ended::Fatal(format!(
            "DROPPEN_RELAY_HUB is {hub}, but the Hub says its origin is {}: set DROPPEN_RELAY_HUB to that",
            challenge["hub"]
        )));
    }
    let nonce = challenge["nonce"]
        .as_str()
        .and_then(unhex)
        .and_then(|n| <[u8; 32]>::try_from(n).ok())
        .ok_or_else(|| Ended::Retry("a challenge without a nonce".into()))?;
    Ok((sink, source, nonce))
}

/// Sign in (registering first when the Hub does not know this relay and a
/// token is configured): the Hub's ticket keys.
pub async fn sign_in(config: &Config, sink: &mut Sink, source: &mut Source, nonce: [u8; 32]) -> Result<Vec<(u8, [u8; 32])>, Ended> {
    let hub = config.hub.clone().unwrap_or_default();
    let time_ms = now_ms();
    sink.send_message(&RelayToHub::Login {
        id: config.id.clone(),
        time_ms,
        sig: login_sig(&config.key, &config.id, &hub, nonce, time_ms),
        version: VERSION.into(),
        features: vec![FEATURE_REVOKE_ROLE.into()],
    })
    .await?;
    let mut answer = next_json(source).await?;
    if answer["t"] == "error" && answer["code"] == "unknown_relay" {
        let Some(token) = &config.registration_token else {
            return Err(Ended::Fatal(format!(
                "the Hub does not know relay {} ({}): ask the Hub's operator for a registration token for relay {} and set DROPPEN_RELAY_REGISTRATION_TOKEN to it",
                config.id, answer["message"], config.id
            )));
        };
        let time_ms = now_ms();
        tracing::info!(id = %config.id, origin = %config.origin, "registering with the Hub");
        sink.send_message(&RelayToHub::Register {
            token: token.clone(),
            sign_key: hex(&config.key.verifying_key().to_bytes()),
            origin: config.origin.clone(),
            version: VERSION.into(),
            time_ms,
            sig: login_sig(&config.key, &config.id, &hub, nonce, time_ms),
            features: vec![FEATURE_REVOKE_ROLE.into()],
        })
        .await?;
        answer = next_json(source).await?;
    }
    match answer["t"].as_str() {
        Some("welcome" | "registered") => {
            if answer["t"] == "registered" {
                tracing::info!(id = %config.id, "registered: the Hub pinned this relay's key");
            }
            Ok(keys_of(&answer["ticket_keys"]))
        }
        // The relay's system clock is outside the Hub's window: never fatal
        // (must not kill the relay process); back off slowly until NTP syncs.
        Some("error") if answer["code"] == "clock_skew" => Err(Ended::ClockSkew {
            message: answer["message"].as_str().unwrap_or_default().to_string(),
            server_time_ms: answer["server_time_ms"].as_u64(),
        }),
        // The Hub could not reach this relay at its origin: often a deploy
        // whose new instance the domain does not route to yet. Try again
        // (the token is not spent by a failed proof).
        Some("error") if answer["code"] == "origin_proof" => Err(Ended::Retry(format!(
            "the Hub could not check this relay's origin yet: {}",
            answer["message"].as_str().unwrap_or_default()
        ))),
        Some("error") => Err(Ended::Fatal(format!(
            "the Hub refused relay {}: {} ({})",
            config.id,
            answer["message"].as_str().unwrap_or_default(),
            answer["code"].as_str().unwrap_or_default()
        ))),
        _ => Err(Ended::Retry(format!("an unexpected answer to the sign-in: {}", answer["t"]))),
    }
}

/// What a relay tells the Hub about itself on every sign-in: its origin
/// (`DROPPEN_RELAY_ORIGIN`, which moves the relay in the Hub's directory when
/// it was changed) and its release. No `city`: the relay has none to name,
/// and leaving it out leaves the Hub's.
fn announce(config: &Config) -> RelayToHub {
    RelayToHub::Meta {
        city: None,
        version: Some(VERSION.into()),
        origin: Some(config.origin.clone()),
    }
}

fn keys_of(v: &Value) -> Vec<(u8, [u8; 32])> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|k| {
            let kid = u8::try_from(k["kid"].as_u64()?).ok()?;
            let key = <[u8; 32]>::try_from(unhex(k["key"].as_str()?)?).ok()?;
            Some((kid, key))
        })
        .collect()
}

async fn session(server: &Arc<Server>) -> (Ended, bool) {
    let signed_in = async {
        let (mut sink, mut source, nonce) = dial(&server.config).await?;
        let keys = sign_in(&server.config, &mut sink, &mut source, nonce).await?;
        // Not waited for: the Hub answers only when it refuses (`origin_proof`,
        // read by `on_message`), and a Hub from before `meta` says nothing.
        sink.send_message(&announce(&server.config)).await?;
        Ok((sink, source, keys))
    };
    let (sink, source, keys) = tokio::select! {
        signed_in = signed_in => match signed_in {
            Ok(s) => s,
            Err(e) => return (e, false),
        },
        () = server.hub_link.cancelled() => return (Ended::Fatal("shutting down".into()), false),
    };
    (run_signed_in(server, sink, source, keys).await, true)
}

async fn run_signed_in(server: &Arc<Server>, mut sink: Sink, mut source: Source, keys: Vec<(u8, [u8; 32])>) -> Ended {
    server.set_keys(keys);
    tracing::info!(id = %server.config.id, hub = ?server.config.hub, "signed in on the Hub");
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    server.set_link(Some(tx));
    let timing = server.config.timing;
    let mut health = tokio::time::interval(timing.health_every);
    let mut usage = tokio::time::interval(timing.usage_every);
    let mut heartbeat = tokio::time::interval(HEARTBEAT);
    heartbeat.tick().await;
    let mut last_heard = Instant::now();
    let mut last_total = server.meter.total();
    let mut last_at = Instant::now();
    loop {
        tokio::select! {
            m = source.next() => {
                let text = match m {
                    Some(Ok(Message::Text(t))) => {
                        last_heard = Instant::now();
                        t
                    }
                    Some(Ok(Message::Close(frame))) => return Ended::Retry(format!("closed: {}", frame.map(|f| f.reason.to_string()).unwrap_or_default())),
                    Some(Ok(Message::Ping(payload))) => {
                        last_heard = Instant::now();
                        if tokio::time::timeout(STEP, sink.send(Message::Pong(payload))).await.is_err() {
                            return Ended::Retry("the Hub did not take a pong in time".into());
                        }
                        continue;
                    }
                    Some(Ok(_)) => {
                        last_heard = Instant::now();
                        continue;
                    }
                    Some(Err(e)) => return Ended::Retry(e.to_string()),
                    None => return Ended::Retry("closed".into()),
                };
                let Ok(v) = serde_json::from_str::<Value>(crate::traffic::got(text.as_str())) else { continue };
                if let Some(end) = on_message(server, &v) {
                    return end;
                }
            }
            Some(text) = rx.recv() => {
                if let Err(end) = sink.send_text(text).await {
                    return end;
                }
            }
            _ = heartbeat.tick() => {
                if last_heard.elapsed() > SILENCE {
                    return Ended::Retry("the Hub went silent".into());
                }
                match tokio::time::timeout(STEP, sink.send(Message::Ping(Vec::new().into()))).await {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => return Ended::Retry(e.to_string()),
                    Err(_) => return Ended::Retry("the Hub did not take a ping in time".into()),
                }
            }
            _ = health.tick() => {
                let (conns, channels) = server.counts();
                let total = server.meter.total();
                let secs = last_at.elapsed().as_secs_f64().max(0.001);
                let rate = ((total - last_total) as f64 / secs) as u64;
                last_total = total;
                last_at = Instant::now();
                let message = RelayToHub::Health {
                    conns: conns as u64,
                    channels: channels as u64,
                    bytes_in_per_s: rate,
                    bytes_out_per_s: rate,
                    load: f64::from(server.load()),
                    version: VERSION.into(),
                };
                if let Err(end) = sink.send_message(&message).await {
                    return end;
                }
            }
            _ = usage.tick() => {
                for report in server.meter.pending() {
                    if let Err(end) = sink.send_message(&RelayToHub::Usage(report)).await {
                        return end;
                    }
                }
            }
            () = server.hub_link.cancelled() => {
                // What is queued goes out, then the close; reading on to the
                // Hub's close means it has read all of it before the socket
                // goes.
                let closing = async {
                    while let Ok(text) = rx.try_recv() {
                        sink.send(Message::Text(crate::traffic::sent(text).into())).await?;
                    }
                    let goodbye = CloseFrame {
                        code: CloseCode::Away,
                        reason: "the relay is stopping".into(),
                    };
                    sink.send(Message::Close(Some(goodbye))).await?;
                    while let Some(m) = source.next().await {
                        if m?.is_close() {
                            break;
                        }
                    }
                    Ok::<(), tokio_tungstenite::tungstenite::Error>(())
                };
                match tokio::time::timeout(CLOSE_WAIT, closing).await {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => tracing::warn!(%error, "the Hub's control link failed while closing"),
                    Err(_) => tracing::warn!("the Hub did not answer the control link's close in time"),
                }
                return Ended::Fatal("shutting down".into());
            }
        }
    }
}

/// One message from the Hub; `Some` ends the link.
fn on_message(server: &Server, v: &Value) -> Option<Ended> {
    match v["t"].as_str() {
        Some("keys") => server.set_keys(keys_of(&v["ticket_keys"])),
        Some("revoke") => {
            if let Some(account) = v["account"].as_str() {
                let at_ms = v["at_ms"].as_u64().unwrap_or_else(now_ms);
                // Unscoped (no `role`, or null): every ticket of the id, as
                // before `revoke-role/1`. A role this relay does not know has
                // no tickets here: nothing to revoke.
                match v["role"].as_str() {
                    None => server.revoke(account, v["id"].as_str(), at_ms),
                    Some("device") => server.revoke_role(account, v["id"].as_str(), Some(TicketRole::Device), at_ms),
                    Some("agent") => server.revoke_role(account, v["id"].as_str(), Some(TicketRole::Agent), at_ms),
                    Some(role) => tracing::warn!(%account, role, "a revocation for a ticket role this relay does not know: ignored"),
                }
            }
        }
        Some("throttle") => {
            if let Some(account) = v["account"].as_str() {
                server.throttle(account, v["bytes_per_sec"].as_u64());
            }
        }
        Some("throttles") => {
            let table: std::collections::HashMap<String, u64> = v["accounts"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|a| Some((a["account"].as_str()?.to_string(), a["bytes_per_sec"].as_u64()?)))
                .collect();
            server.throttle_snapshot(&table);
        }
        Some("replayed") => server.mark_synced(),
        Some("drain") => {
            tracing::info!("the Hub asked this relay to drain");
            server.goaway(1_000, "drain");
        }
        Some("usage_ok") => {
            if let (Some(boot), Some(seq)) = (v["boot"].as_str(), v["seq"].as_u64()) {
                server.meter.ack(boot, seq);
            }
        }
        Some("error") => {
            let code = v["code"].as_str().unwrap_or_default();
            match code {
                "retired" => {
                    tracing::warn!(code, message = %v["message"], "the Hub reported an error");
                    return Some(Ended::Fatal("the Hub retired this relay".into()));
                }
                // Signed in, the only thing the Hub proves is the origin the
                // relay named in `meta`, and it has kept the old one. Not a
                // reason to drop the link (the relay still serves, meters and
                // takes revocations); but until it is fixed, clients are told
                // the old origin and the relay refuses sign-ins that name it.
                "origin_proof" => tracing::warn!(
                    origin = %server.config.origin,
                    message = %v["message"],
                    "the Hub kept this relay's old origin: it could not check the proof at the new one, DROPPEN_RELAY_ORIGIN; \
                     until it can, clients are still sent to the old origin, and this relay refuses their sign-ins (4401). \
                     Make the new origin reach this relay (DNS and TLS), then restart it, or set the old origin back"
                ),
                _ => tracing::warn!(code, message = %v["message"], "the Hub reported an error"),
            }
        }
        _ => {}
    }
    None
}

/// `droppen-relay deregister`: sign in and retire this relay at the Hub.
pub async fn deregister(config: &Config, reason: &str) -> Result<(), String> {
    let (mut sink, mut source, nonce) = dial(config).await.map_err(describe)?;
    sign_in(config, &mut sink, &mut source, nonce).await.map_err(describe)?;
    sink.send_message(&RelayToHub::Deregister { reason: reason.into() }).await.map_err(describe)?;
    loop {
        let v = next_json(&mut source).await.map_err(describe)?;
        if v["t"] == "deregistered" {
            return Ok(());
        }
    }
}

/// `droppen-relay rotate-key`: sign in under the current key and have the
/// Hub pin `new` instead (both keys sign the challenge).
pub async fn rotate(config: &Config, new: &ed25519_dalek::SigningKey) -> Result<(), String> {
    let (mut sink, mut source, nonce) = dial(config).await.map_err(describe)?;
    sign_in(config, &mut sink, &mut source, nonce).await.map_err(describe)?;
    let time_ms = now_ms();
    let hub = config.hub.clone().unwrap_or_default();
    sink.send_message(&RelayToHub::Rotate {
        new_key: hex(&new.verifying_key().to_bytes()),
        time_ms,
        sig_new: login_sig(new, &config.id, &hub, nonce, time_ms),
    })
    .await
    .map_err(describe)?;
    loop {
        let v = next_json(&mut source).await.map_err(describe)?;
        match v["t"].as_str() {
            Some("rotated") => return Ok(()),
            Some("error") if v["code"] == "clock_skew" => {
                let hint = format_skew_hint(now_ms(), v["server_time_ms"].as_u64());
                return Err(format!(
                    "the Hub refused key rotation due to clock skew ({}): {hint}",
                    v["message"].as_str().unwrap_or_default()
                ));
            }
            Some("error") => return Err(format!("the Hub refused: {}", v["message"])),
            _ => {}
        }
    }
}

fn describe(e: Ended) -> String {
    match e {
        Ended::Retry(s) | Ended::Fatal(s) => s,
        Ended::ClockSkew { message, server_time_ms } => {
            let hint = format_skew_hint(now_ms(), server_time_ms);
            if message.is_empty() {
                format!("the Hub refused sign-in due to clock skew: {hint}")
            } else {
                format!("the Hub refused sign-in due to clock skew ({message}): {hint}")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the Hub is told as the relay's version is the release, the one
    /// `droppen-server --version` reports, and not this crate's `0.1.0`.
    #[test]
    fn the_version_is_the_servers_release_not_this_crates() {
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../droppen-server/Cargo.toml");
        // Built without the rest of the workspace (see `build.rs`): nothing to compare with.
        let Ok(text) = std::fs::read_to_string(manifest) else { return };
        let release = text
            .lines()
            .skip_while(|line| line.trim() != "[package]")
            .skip(1)
            .take_while(|line| !line.starts_with('['))
            .find_map(|line| line.strip_prefix("version = \"")?.strip_suffix('"'))
            .expect("the server's [package] version");
        assert_eq!(VERSION, release);
    }

    #[test]
    fn describe_clock_skew_includes_calibration_guidance() {
        let text = describe(Ended::ClockSkew {
            message: "clock too far off".into(),
            server_time_ms: Some(1_700_000_000_000),
        });
        assert!(text.contains("clock skew") && text.contains("NTP"), "{text}");
    }

    #[tokio::test(start_paused = true)]
    async fn uplink_clock_skew_backs_off_slowly_and_wakes_on_clock_jump() {
        use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

        struct FakeClock {
            wall: AtomicU64,
            mono: AtomicU64,
        }
        impl DualClock for FakeClock {
            fn wall_ms(&self) -> u64 {
                self.wall.load(Ordering::SeqCst)
            }
            fn mono_ms(&self) -> u64 {
                self.mono.load(Ordering::SeqCst)
            }
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let hub_origin = format!("ws://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let attempts = Arc::new(AtomicUsize::new(0));
        let sent_skew = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let attempts_srv = attempts.clone();
        let sent_skew_srv = sent_skew.clone();
        let hub_for_srv = hub_origin.clone();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let n = attempts_srv.fetch_add(1, Ordering::SeqCst) + 1;
                let sent_skew_c = sent_skew_srv.clone();
                let hub_str = hub_for_srv.clone();
                tokio::spawn(async move {
                    let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
                    let challenge = serde_json::json!({"t": "challenge", "nonce": "aa".repeat(32), "hub": hub_str, "version": 1});
                    let _ = ws.send(Message::Text(challenge.to_string().into())).await;
                    let _ = ws.next().await;
                    if n == 1 {
                        let err = serde_json::json!({"t": "error", "code": "clock_skew", "message": "skewed", "server_time_ms": 1_700_000_000_000u64});
                        let _ = ws.send(Message::Text(err.to_string().into())).await;
                        let _ = ws.close(None).await;
                        sent_skew_c.store(true, Ordering::SeqCst);
                    } else {
                        let ok = serde_json::json!({"t": "welcome", "id": "sin-1", "ticket_keys": []});
                        let _ = ws.send(Message::Text(ok.to_string().into())).await;
                        while ws.next().await.is_some() {}
                    }
                });
            }
        });

        let config = Config {
            bind: "127.0.0.1:0".parse().unwrap(),
            origin: "ws://127.0.0.1:9001".into(),
            hub: Some(hub_origin),
            id: "sin-1".into(),
            key: ed25519_dalek::SigningKey::from_bytes(&[7; 32]),
            registration_token: None,
            pinned_keys: None,
            state_dir: None,
            trust_proxy: crate::config::TrustProxy::None,
            max_conns: 100,
            drain: Duration::from_secs(5),
            timing: crate::config::Timing::default(),
        };
        let server = Server::new(config);
        let clock = Arc::new(FakeClock {
            wall: AtomicU64::new(1_700_000_600_000),
            mono: AtomicU64::new(10_000),
        });
        let task = tokio::spawn(run_with_clock(server.clone(), clock.clone()));

        // Wait for first attempt's clock_skew error to be delivered and processed into wait_clock_skew.
        for _ in 0..80 {
            if sent_skew.load(Ordering::SeqCst) {
                break;
            }
            tokio::task::yield_now().await;
            tokio::time::advance(Duration::from_millis(50)).await;
        }
        assert!(sent_skew.load(Ordering::SeqCst));
        assert_eq!(attempts.load(Ordering::SeqCst), 1);

        // Pump 4s (80 * 50ms) across real loopback I/O: still in slow backoff (>= 15s),
        // must NOT retry yet (kills 500ms / 1s fast-retry regressions) and must NOT exit fatally.
        for _ in 0..80 {
            assert_eq!(attempts.load(Ordering::SeqCst), 1, "uplink must remain in slow backoff");
            tokio::task::yield_now().await;
            tokio::time::advance(Duration::from_millis(50)).await;
        }
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert!(!task.is_finished(), "clock_skew must not terminate relay uplink fatally");

        // Simulate NTP stepping wall clock back by 10 minutes (> 15s jump) and advance 10s poll interval.
        clock.wall.store(1_700_000_000_000, Ordering::SeqCst);
        clock.mono.store(20_000, Ordering::SeqCst);
        tokio::time::advance(Duration::from_secs(10)).await;
        for _ in 0..80 {
            if attempts.load(Ordering::SeqCst) >= 2 {
                break;
            }
            tokio::task::yield_now().await;
            tokio::time::advance(Duration::from_millis(50)).await;
        }
        assert_eq!(attempts.load(Ordering::SeqCst), 2, "clock jump must interrupt slow backoff immediately");
        server.hub_link.cancel();
        let _ = task.await;
    }
}
