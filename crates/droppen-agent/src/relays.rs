//! The agent on the account's relays (`docs/relay-and-plans.md` §2.6–§2.9).
//!
//! The hub tells the agent which relays the account uses (`relay_set {relays,
//! emergency, limit, directory}`, after `welcome` and on every change); the
//! agent asks it for a ticket for each (`relay_tickets`, renewed before they
//! run out) and signs in on every one of them (`/v1/connect`, a
//! `RelayAgent` signature over the relay's origin). A device's channel then
//! arrives on whichever relay it chose: the same `OPEN` and Noise handshake as
//! on the hub, accepted by [`super::link`]'s rules, each connection with its
//! own routes — so a channel is known by (relay, `ch`).
//!
//! - **Where it dials.** A relay names its own origin and is not trusted
//!   with the networks behind this machine (`droppen_proto::netpolicy`). Taken
//!   from `relay_set`: ids `[a-z][a-z0-9-]{0,31}`, origins `wss://host[:port]`
//!   of at most 256 characters, written as a URL parser writes them back, at
//!   a public name or address (no loopback, private, link-local, metadata,
//!   CGNAT, `localhost`, single-label or `*.internal`-style names); 16 relays
//!   to be on (`relays` and `emergency` together) and 64 to measure at most,
//!   the first of any id or origin listed twice; the rest is ignored. Every
//!   connection and every ping resolves the name here and dials only if every
//!   address it resolves to is public — or, for a public-looking name, if
//!   every one is a local proxy's fake address (`198.18.0.0/15`, fake-ip mode:
//!   the proxy carries the connection, TLS still verifies the name); pings
//!   follow no redirects and use no proxy. `DROPPEN_AGENT_RELAY_INSECURE=1` (local
//!   testing only) allows loopback besides, and plain `ws://` to loopback only.
//! - **Measuring.** Every 15 minutes (and when the list changes) the agent
//!   times `GET /v1/ping` on every listed relay — four requests, the first
//!   dropped (DNS, TLS), the median of the rest; a relay still being timed
//!   is not timed again meanwhile — and tells the hub
//!   (`relay_state {rtts, attached}`) when what it is signed in on changed or
//!   a round trip moved by more than 20%. Devices add it to their own to
//!   choose a relay.
//! - **Independent of the hub.** Relay connections live on while the hub is
//!   down or deploying: tickets last 15 minutes and a relay that lost its own
//!   link to the hub keeps established connections for two hours.
//! - **Leaving.** A relay dropped from the set is left once no channel is
//!   open on it. A relay that says `goaway` is draining: its channels move on
//!   (the device opens new ones elsewhere) and the agent reconnects once it
//!   is back.
//! - `DROPPEN_AGENT_RELAYS=0` turns all of this off (then devices can reach this
//!   machine only while the hub still relays; after the cut-over, not at all).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use droppen_proto::clock_skew::{ClockJumpDetector, ClockSkewBackoff};
use droppen_proto::frame::Frame;
use droppen_proto::netpolicy::{self, proxy_fake};
use droppen_proto::sig::{HubLogin, LoginRole};
use droppen_proto::wire::agent::AgentToHub;
use droppen_proto::wire::connect::PeerToRelay;
use serde_json::Value;
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::Message;
use tokio_util::sync::CancellationToken;

use super::hub::{self, Backoff, Peer, WireText, HEARTBEAT, SILENCE};
use super::link::{drop_ended, drop_removed, expire_pending, on_channel_frame, Pending, Routes, Shared};
use droppen_base::text::{hex, unhex32};
use droppen_base::time::now_ms_u64;

/// What this agent names in `agent_info` when it attaches to relays.
pub const FEATURE: &str = "relays/1";
/// Tickets are asked for again when they have less than this left.
const RENEW_BEFORE_MS: u64 = 5 * 60 * 1000;
const MEASURE_EVERY: Duration = Duration::from_secs(15 * 60);
/// At most this many relays to be on (`relays` and `emergency` together)…
const MAX_WANTED: usize = 16;
/// …and to measure (`directory`).
const MAX_DIRECTORY: usize = 64;
/// The longest origin taken.
const MAX_ORIGIN: usize = 256;

/// Whether this instance attaches to relays (`DROPPEN_AGENT_RELAYS=0` turns it off).
pub fn enabled() -> bool {
    droppen_base::env::flag_or("DROPPEN_AGENT_RELAYS", true)
}

/// Whether relays on loopback may be used, `ws://` among them
/// (`DROPPEN_AGENT_RELAY_INSECURE=1`; local testing only).
fn insecure() -> bool {
    droppen_base::env::var("DROPPEN_AGENT_RELAY_INSECURE").as_deref() == Some("1")
}

/// What the manager hears.
pub enum Event {
    /// `relay_set` or `relay_tickets` from the hub.
    Hub(Value),
    /// Signed in on the hub: where control messages go.
    HubUp(mpsc::UnboundedSender<String>),
    /// The hub connection went away.
    HubDown,
    /// A relay connection signed in (`true`) or ended, tagged with its connection generation.
    Attached(String, u64, bool),
    /// Round trips measured: the relays tried, and those that answered.
    Measured(Vec<String>, BTreeMap<String, u32>),
    /// A relay refused this agent's ticket as revoked (or closed its
    /// connection 4403): the hub revoked the tickets issued to this machine so
    /// far, so that one is dropped and a fresh one asked for.
    Revoked(String, u64),
}

/// What a relay closes a connection with when the hub revoked the ticket's
/// holder (`droppen_relay_core::server::CLOSE_REVOKED`).
const CLOSE_REVOKED: u16 = 4403;

/// Why a relay session ended in error.
enum RelayErr {
    Revoked,
    ClockSkew { message: String, server_time_ms: Option<u64> },
    Other(String),
}

impl From<String> for RelayErr {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}

impl From<&str> for RelayErr {
    fn from(message: &str) -> Self {
        Self::Other(message.to_string())
    }
}

/// The manager's mailbox.
#[derive(Clone)]
pub struct Handle {
    tx: mpsc::UnboundedSender<Event>,
}

impl Handle {
    /// Tell the manager.
    pub fn send(&self, event: Event) {
        let _ = self.tx.send(event);
    }
}

/// Start the manager.
pub(super) fn spawn(shared: Arc<Shared>) -> Handle {
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(manage(shared, rx, tx.clone()));
    Handle { tx }
}

/// A relay this agent should be on.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Wanted {
    origin: String,
}

/// A running relay connection.
struct Conn {
    generation: u64,
    origin: String,
    ticket: watch::Sender<Option<(String, u64)>>,
    cancel: CancellationToken,
    channels: Arc<AtomicUsize>,
    done: tokio::task::JoinHandle<()>,
}

struct Manager {
    shared: Arc<Shared>,
    events: mpsc::UnboundedSender<Event>,
    next_gen: u64,
    wanted: BTreeMap<String, Wanted>,
    /// Every listed relay: `id → origin`.
    directory: BTreeMap<String, String>,
    tickets: HashMap<String, (String, u64)>,
    conns: HashMap<String, Conn>,
    hub: Option<mpsc::UnboundedSender<String>>,
    attached: BTreeSet<String>,
    rtts: BTreeMap<String, u32>,
    reported: Option<(BTreeMap<String, u32>, BTreeSet<String>)>,
    asked_ms: u64,
    /// `DROPPEN_AGENT_RELAY_INSECURE=1`: relays on loopback too (local testing).
    insecure: bool,
    /// Pings, by the same rules as connections (`None` if it cannot be built).
    http: Option<reqwest::Client>,
    measuring: Measuring,
}

async fn manage(shared: Arc<Shared>, mut rx: mpsc::UnboundedReceiver<Event>, events: mpsc::UnboundedSender<Event>) {
    let mut m = Manager {
        shared: shared.clone(),
        events,
        next_gen: 1,
        wanted: BTreeMap::new(),
        directory: BTreeMap::new(),
        tickets: HashMap::new(),
        conns: HashMap::new(),
        hub: None,
        attached: BTreeSet::new(),
        rtts: BTreeMap::new(),
        reported: None,
        asked_ms: 0,
        insecure: insecure(),
        http: None,
        measuring: Measuring::default(),
    };
    m.http = http_client(m.insecure);
    if m.http.is_none() {
        tracing::warn!("cannot build the HTTP client relays are measured with; not measuring");
    }
    let mut tick = tokio::time::interval(Duration::from_secs(30));
    let mut measure = tokio::time::interval(MEASURE_EVERY);
    measure.tick().await;
    loop {
        tokio::select! {
            event = rx.recv() => match event {
                Some(event) => m.on_event(event),
                None => break,
            },
            _ = tick.tick() => {
                m.ask_tickets(false);
                m.reconcile();
            }
            _ = measure.tick() => m.measure(),
            () = shared.cancel.cancelled() => break,
        }
    }
    for (_, conn) in m.conns.drain() {
        conn.cancel.cancel();
    }
}

/// A relay id: `[a-z][a-z0-9-]{0,31}`.
fn id_ok(id: &str) -> bool {
    let b = id.as_bytes();
    (1..=32).contains(&b.len()) && b[0].is_ascii_lowercase() && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// Whether this agent may dial a relay at `origin`, judged on its text:
/// `wss://host[:port]` written the one way a URL parser writes it back (lower
/// case, no default port, no user, path, query or fragment), at a public name
/// or address ([`netpolicy::host_allowed`]). Local testing (`insecure`)
/// allows loopback besides, and plain `ws://` to loopback only.
fn origin_ok(origin: &str, insecure: bool) -> bool {
    if origin.len() > MAX_ORIGIN || origin.contains('@') {
        return false;
    }
    let Ok(url) = reqwest::Url::parse(origin) else { return false };
    // No parser differentials: what is dialled is exactly what was checked.
    if url.as_str().strip_suffix('/') != Some(origin) || !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let Some(host) = url.host_str() else { return false };
    let host = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
    match url.scheme() {
        "wss" => netpolicy::host_allowed(host, insecure),
        "ws" => insecure && (host == "localhost" || host.parse().is_ok_and(netpolicy::is_loopback)),
        _ => false,
    }
}

/// The relays of `{id, origin}` lists, at most `cap` of them: sane ids
/// ([`id_ok`]), origins this agent may dial ([`origin_ok`]), the first of an
/// id or origin listed twice.
fn relay_list<'a>(lists: impl IntoIterator<Item = &'a Value>, cap: usize, insecure: bool) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut refused = 0usize;
    for r in lists.into_iter().flat_map(|v| v.as_array().into_iter().flatten()) {
        if out.len() == cap {
            refused += 1;
            break;
        }
        let (Some(id), Some(origin)) = (r["id"].as_str(), r["origin"].as_str()) else {
            refused += 1;
            continue;
        };
        if !id_ok(id) || !origin_ok(origin, insecure) {
            refused += 1;
            continue;
        }
        if out.iter().any(|(i, o)| i == id || o == origin) {
            continue;
        }
        out.push((id.to_string(), origin.to_string()));
    }
    if refused > 0 {
        tracing::warn!(
            refused,
            "ignored relays the hub listed: a bad id, an origin this agent does not dial, or too many"
        );
    }
    out
}

/// Whether `name` may resolve to a local proxy's fake addresses: a name that
/// looks public. Those are dialled over TLS only, which verifies the name
/// ([`origin_ok`] takes plain `ws://` to `localhost` and loopback literals
/// only, and `localhost` is not one of them).
fn fake_ok(name: &str) -> bool {
    !netpolicy::internal_name(name)
}

/// The addresses that may be dialled, all of them: none if any one is
/// internal (a name that resolves partly inside the network is refused).
/// `name` is what they were resolved from (`None`: an address literal).
///
/// One exception, for names only: a proxy in fake-ip mode answers every name
/// with an address in `198.18.0.0/15` and carries the connection itself, so
/// a relay behind such a proxy resolves to nothing else. A name ([`fake_ok`])
/// whose addresses are *all* in that range is dialled: whatever the proxy
/// connects it to, TLS verifies the relay's name, so it cannot steer this
/// agent to a plaintext service inside the network. An address literal in
/// that range, or a name that resolves to it and to anything refused, is
/// still refused (`droppen_proto::netpolicy` itself, which the hub vets relay
/// origins with, keeps refusing the range).
fn vet(addrs: Vec<SocketAddr>, allow_loopback: bool, name: Option<&str>) -> Result<Vec<SocketAddr>, String> {
    if addrs.is_empty() {
        return Err("it resolves to no address".into());
    }
    if name.is_some_and(fake_ok) && addrs.iter().all(|a| proxy_fake(a.ip())) {
        return Ok(addrs);
    }
    match addrs.iter().find(|a| !netpolicy::allowed(a.ip(), allow_loopback)) {
        Some(a) => Err(format!("it resolves to {}, which this agent does not dial", a.ip())),
        None => Ok(addrs),
    }
}

/// Whether a relay was reached through a proxy's fake address yet: said once
/// a run, not on every reconnect or ping.
static THROUGH_FAKE_IP: AtomicBool = AtomicBool::new(false);

/// Resolve `host` here and keep it only if every address passes [`vet`].
async fn lookup(host: &str, port: u16, allow_loopback: bool) -> Result<Vec<SocketAddr>, String> {
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port)).await.map_err(|e| format!("{host}: {e}"))?.collect();
    let addrs = vet(addrs, allow_loopback, Some(host)).map_err(|e| format!("{host}: {e}"))?;
    if addrs.iter().all(|a| proxy_fake(a.ip())) && !THROUGH_FAKE_IP.swap(true, Ordering::Relaxed) {
        tracing::info!(
            %host,
            address = %addrs[0].ip(),
            "a relay resolves to a local proxy's fake address (fake-ip DNS); dialling it through the proxy, TLS still verifies the relay's name"
        );
    }
    Ok(addrs)
}

/// Where the host of a vetted origin may be dialled: an address literal as
/// it is, a name by [`lookup`].
async fn resolve(host: &str, port: u16, allow_loopback: bool) -> Result<Vec<SocketAddr>, String> {
    let bare = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
    if !netpolicy::host_allowed(bare, allow_loopback) {
        return Err(format!("{host}: not a host this agent dials"));
    }
    match bare.parse() {
        Ok(ip) => vet(vec![SocketAddr::new(ip, port)], allow_loopback, None),
        Err(_) => lookup(bare, port, allow_loopback).await,
    }
}

/// The pings' resolver: names resolve to addresses that pass [`vet`] or to
/// nothing. (Address literals never reach a resolver: [`ping`] checks them.)
struct Resolver {
    allow_loopback: bool,
}

impl reqwest::dns::Resolve for Resolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        let allow_loopback = self.allow_loopback;
        Box::pin(async move {
            let addrs = resolve(&host, 0, allow_loopback).await?;
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// The client relays are pinged with: no redirects, no proxy (it would
/// resolve the name itself), names resolved by [`Resolver`].
fn http_client(insecure: bool) -> Option<reqwest::Client> {
    droppen_base::outbound::ensure_tls_provider();
    reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .dns_resolver(Arc::new(Resolver { allow_loopback: insecure }))
        .build()
        .ok()
}

/// The websocket to `<origin>/v1/connect`, over a TCP connection dialled
/// here to an address the rules allow; TLS (its SNI) and `Host` still name
/// the origin's host.
async fn connect(origin: &str, insecure: bool) -> Result<hub::Socket, String> {
    if !origin_ok(origin, insecure) {
        return Err(format!("{origin}: not an origin this agent dials"));
    }
    let url = reqwest::Url::parse(origin).map_err(|e| format!("{origin}: {e}"))?;
    let (Some(host), Some(port)) = (url.host_str(), url.port_or_known_default()) else {
        return Err(format!("{origin}: no host"));
    };
    let addrs = resolve(host, port, insecure).await?;
    if url.scheme() == "ws" && addrs.iter().any(|a| !netpolicy::is_loopback(a.ip())) {
        return Err(format!("{origin}: plain ws:// only on this device"));
    }
    let mut failed = String::new();
    let mut stream = None;
    for addr in addrs {
        match tokio::net::TcpStream::connect(addr).await {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(e) => failed = format!("{origin} ({addr}): {e}"),
        }
    }
    let stream = stream.ok_or(failed)?;
    let _ = stream.set_nodelay(true);
    let request = format!("{origin}/v1/connect");
    let (socket, _) = tokio_tungstenite::client_async_tls_with_config(request.as_str(), stream, None, None)
        .await
        .map_err(|e| format!("{request}: {e}"))?;
    Ok(socket)
}

/// The relays being measured, so a relay is measured once at a time.
#[derive(Clone, Default)]
struct Measuring(Arc<Mutex<BTreeSet<String>>>);

/// Relays being measured, until this is dropped.
struct InFlight {
    ids: Vec<String>,
    measuring: Measuring,
}

impl Measuring {
    /// Of `targets`, those not being measured already, now marked as being.
    fn begin(&self, targets: Vec<(String, String)>) -> (Vec<(String, String)>, InFlight) {
        let mut set = self.0.lock().expect("measuring");
        let targets: Vec<(String, String)> = targets.into_iter().filter(|(id, _)| set.insert(id.clone())).collect();
        let ids = targets.iter().map(|(id, _)| id.clone()).collect();
        (
            targets,
            InFlight {
                ids,
                measuring: self.clone(),
            },
        )
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        let mut set = self.measuring.0.lock().unwrap_or_else(|e| e.into_inner());
        for id in &self.ids {
            set.remove(id);
        }
    }
}

impl Manager {
    fn on_event(&mut self, event: Event) {
        match event {
            Event::Hub(v) if v["t"] == "relay_set" => {
                let wanted: BTreeMap<String, Wanted> = relay_list([&v["relays"], &v["emergency"]], MAX_WANTED, self.insecure)
                    .into_iter()
                    .map(|(id, origin)| (id, Wanted { origin }))
                    .collect();
                let directory: BTreeMap<String, String> = relay_list([&v["directory"]], MAX_DIRECTORY, self.insecure).into_iter().collect();
                let new_dir = directory != self.directory;
                if wanted != self.wanted {
                    tracing::info!(relays = ?wanted.keys().collect::<Vec<_>>(), "the account's relays");
                }
                self.wanted = wanted;
                self.directory = directory;
                self.rtts.retain(|id, _| self.directory.contains_key(id));
                self.ask_tickets(true);
                self.reconcile();
                if new_dir {
                    self.measure();
                }
            }
            Event::Hub(v) if v["t"] == "relay_tickets" => {
                for t in v["tickets"].as_array().into_iter().flatten() {
                    let (Some(relay), Some(ticket), Some(expires)) = (t["relay"].as_str(), t["ticket"].as_str(), t["expires_ms"].as_u64()) else {
                        continue;
                    };
                    self.tickets.insert(relay.to_string(), (ticket.to_string(), expires));
                    if let Some(conn) = self.conns.get(relay) {
                        conn.ticket.send_replace(Some((ticket.to_string(), expires)));
                    }
                }
                for e in v["errors"].as_array().into_iter().flatten() {
                    tracing::info!(relay = %e["relay"], error = %e["error"], "no ticket for a relay");
                }
                self.reconcile();
            }
            Event::Hub(_) => {}
            Event::HubUp(text) => {
                self.hub = Some(text);
                self.reported = None;
                self.asked_ms = 0;
                self.ask_tickets(true);
                self.report();
            }
            Event::HubDown => self.hub = None,
            Event::Attached(id, generation, up) => {
                // Ignore events from a cancelled or superseded connection generation.
                if self.conns.get(&id).is_none_or(|c| c.generation != generation) {
                    return;
                }
                if up {
                    self.attached.insert(id);
                } else {
                    self.attached.remove(&id);
                }
                self.report();
            }
            Event::Revoked(id, generation) => {
                if self.conns.get(&id).is_some_and(|c| c.generation != generation) {
                    return;
                }
                // Never try that ticket again: ask for a fresh one now (at
                // most every 20 s, else at the next tick) — not only once it
                // nears expiry, which kept this machine off the relay for
                // minutes after a revocation.
                tracing::info!(relay = %id, "a relay refused this machine's ticket as revoked; asking for a fresh one");
                self.tickets.remove(&id);
                if let Some(conn) = self.conns.get(&id) {
                    conn.ticket.send_replace(None);
                }
                self.ask_tickets(false);
            }
            Event::Measured(tried, rtts) => {
                for id in tried {
                    match rtts.get(&id) {
                        Some(ms) => self.rtts.insert(id, *ms),
                        None => self.rtts.remove(&id),
                    };
                }
                self.rtts.retain(|id, _| self.directory.contains_key(id));
                self.report();
            }
        }
    }

    /// Ask the hub for tickets for the wanted relays whose tickets run out
    /// soon (all of them with `now`).
    fn ask_tickets(&mut self, all: bool) {
        let Some(hub) = &self.hub else { return };
        let now = now_ms_u64();
        let due: Vec<&String> = self
            .wanted
            .keys()
            .filter(|id| all || self.tickets.get(*id).is_none_or(|(_, exp)| *exp < now + RENEW_BEFORE_MS))
            .collect();
        if due.is_empty() || (!all && now.saturating_sub(self.asked_ms) < 20_000) {
            return;
        }
        self.asked_ms = now;
        for chunk in due.chunks(8) {
            let relays = chunk.iter().map(|id| id.to_string()).collect();
            let _ = hub.send(AgentToHub::RelayTickets { relays }.text());
        }
    }

    /// Start a connection to every wanted relay with a ticket; leave the
    /// ones no longer wanted once their channels are gone.
    fn reconcile(&mut self) {
        let now = now_ms_u64();
        let mut attached_changed = false;
        self.conns.retain(|id, c| {
            if c.done.is_finished() {
                if self.attached.remove(id) {
                    attached_changed = true;
                }
                false
            } else {
                true
            }
        });
        for (id, w) in &self.wanted {
            let Some(ticket) = self.tickets.get(id).filter(|(_, exp)| *exp > now) else {
                continue;
            };
            if let Some(conn) = self.conns.get(id) {
                if conn.origin == w.origin {
                    continue;
                }
                conn.cancel.cancel();
                if self.attached.remove(id) {
                    attached_changed = true;
                }
            }
            let generation = self.next_gen;
            self.next_gen = self.next_gen.wrapping_add(1).max(1);
            let (tx, rx) = watch::channel(Some(ticket.clone()));
            let cancel = CancellationToken::new();
            let channels = Arc::new(AtomicUsize::new(0));
            let done = tokio::spawn(run(
                self.shared.clone(),
                id.clone(),
                generation,
                Target {
                    origin: w.origin.clone(),
                    insecure: self.insecure,
                },
                rx,
                cancel.clone(),
                channels.clone(),
                self.events.clone(),
            ));
            self.conns.insert(
                id.clone(),
                Conn {
                    generation,
                    origin: w.origin.clone(),
                    ticket: tx,
                    cancel,
                    channels,
                    done,
                },
            );
        }
        let leaving: Vec<String> = self
            .conns
            .iter()
            .filter(|(id, c)| !self.wanted.contains_key(*id) && c.channels.load(Ordering::Relaxed) == 0)
            .map(|(id, _)| id.clone())
            .collect();
        for id in leaving {
            tracing::info!(relay = %id, "leaving a relay the account no longer uses");
            if let Some(c) = self.conns.remove(&id) {
                c.cancel.cancel();
            }
            if self.attached.remove(&id) {
                attached_changed = true;
            }
        }
        if attached_changed {
            self.report();
        }
    }

    /// Time every listed relay (in the background), but none that is
    /// still being timed.
    fn measure(&self) {
        let Some(http) = self.http.clone() else { return };
        let targets: Vec<(String, String)> = self.directory.iter().map(|(i, o)| (i.clone(), o.clone())).collect();
        let (targets, in_flight) = self.measuring.begin(targets);
        if targets.is_empty() {
            return;
        }
        let events = self.events.clone();
        let insecure = self.insecure;
        tokio::spawn(async move {
            let mut rtts = BTreeMap::new();
            let mut tried = Vec::new();
            for (id, origin) in targets {
                if let Some(ms) = ping(&http, &origin, insecure).await {
                    rtts.insert(id.clone(), ms);
                }
                tried.push(id);
            }
            drop(in_flight);
            let _ = events.send(Event::Measured(tried, rtts));
        });
    }

    /// `relay_state` to the hub, when what it knows moved.
    fn report(&mut self) {
        let Some(hub) = &self.hub else { return };
        let moved = match &self.reported {
            None => true,
            Some((rtts, attached)) => {
                *attached != self.attached
                    || self.rtts.keys().ne(rtts.keys())
                    || self
                        .rtts
                        .iter()
                        .any(|(id, ms)| rtts.get(id).is_none_or(|old| ms.abs_diff(*old) * 5 > (*old).max(1)))
            }
        };
        if !moved {
            return;
        }
        let state = AgentToHub::RelayState {
            rtts: self.rtts.clone(),
            attached: self.attached.clone(),
        };
        let _ = hub.send(state.text());
        self.reported = Some((self.rtts.clone(), self.attached.clone()));
    }
}

/// The round trip to a relay: four `GET /v1/ping`, the first dropped, the
/// median of the rest (ms). `http` is [`http_client`]'s.
async fn ping(http: &reqwest::Client, origin: &str, insecure: bool) -> Option<u32> {
    // Address literals never reach the client's resolver: checked here.
    if !origin_ok(origin, insecure) {
        return None;
    }
    let url = format!("{}/v1/ping", web_of(origin));
    let mut samples = Vec::new();
    for i in 0..4 {
        let t0 = Instant::now();
        let ok = http.get(&url).send().await.is_ok_and(|r| r.status().is_success());
        if !ok {
            return None;
        }
        if i > 0 {
            samples.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
    }
    samples.sort_by(|a, b| a.total_cmp(b));
    Some(samples[samples.len() / 2].round().max(1.0) as u32)
}

/// `wss://x` → `https://x`, `ws://` → `http://`.
fn web_of(origin: &str) -> String {
    match origin.split_once("://") {
        Some(("ws", rest)) => format!("http://{rest}"),
        Some((_, rest)) => format!("https://{rest}"),
        None => origin.to_string(),
    }
}

/// Where a relay connection goes: the relay's origin, and whether local
/// testing allows loopback ([`insecure`]).
struct Target {
    origin: String,
    insecure: bool,
}

/// One relay, for as long as it is wanted: sign in, serve channels,
/// reconnect with jittered backoff.
async fn run(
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

/// Borrowed context fixed across reconnects for one relay connection task ([`run`]), passed into each [`RelayLink::session`].
#[derive(Clone, Copy)]
struct RelayLink<'a> {
    /// Agent-wide state shared with the hub link and channel handlers ([`Shared`]: identity, chain version, clock-skew state, hub sender).
    shared: &'a Arc<Shared>,
    /// Relay identifier from the hub's `relay_set` (e.g. `sin-1`), used in logs, clock-skew tracking, and [`Event`] tags.
    id: &'a str,
    /// Generation assigned by [`Manager::reconcile`] for this connection task, echoed in [`Event::Attached`] and [`Event::Revoked`].
    generation: u64,
    /// Dial target ([`Target::origin`] and loopback-testing [`Target::insecure`] flag) fixed for this connection generation.
    target: &'a Target,
    /// Current open channel count on this relay, updated by [`Self::session`] and read by [`Manager::reconcile`] before leaving.
    channels: &'a Arc<AtomicUsize>,
    /// Event mailbox back to [`Manager`]; [`Self::session`] reports [`Event::Attached`] on sign-in, while [`run`] reports close and [`Event::Revoked`].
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
                            on_channel_frame(shared, frame, &mut routes, &mut pending, &frames_tx, &hub_text());
                            channels.store(routes.len(), Ordering::Relaxed);
                        }
                        Message::Text(text) => {
                            let Ok(v) = serde_json::from_str::<Value>(crate::aggregator::traffic::relay_in(text.as_str())) else { continue };
                            match v["t"].as_str() {
                                Some("goaway") => tracing::info!(relay = %id, reason = %v["reason"], "the relay is draining"),
                                Some("error") => tracing::warn!(relay = %id, code = %v["code"], message = %v["message"], "the relay reported an error"),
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

#[cfg(test)]
mod tests;
