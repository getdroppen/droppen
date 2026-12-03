//! The enrolled agent's one outbound connection to its hub, kept up for as
//! long as the server runs.
//!
//! On every (re)connection it signs in as the machine, follows the account's
//! device chain from where it left off (refusing rollbacks and forks), keeps
//! the attestations the hub relays, opens machine keys left in its mailbox,
//! and answers `OPEN`s from devices as the Noise responder
//! ([`droppen_proto::handshake::accept`] with its own live clock, the freshness
//! gate and the replay guard). Each accepted channel runs on
//! [`droppen_proto::driver`], and every stream a device opens on it is bridged to
//! this server's loopback API ([`super::bridge`]).
//!
//! A device that offers sequenced frames ([`droppen_proto::path::CLIENT_FEATURE`]
//! in its hello) gets a two-path channel, and may ask on its signaling
//! stream for a direct path ([`super::direct`], [`droppen_proto::direct::serve`]):
//! the direct hello is admitted by [`admit::LinkAdmit`] under exactly the
//! rules above, and the direct path lives and dies with its channel — a
//! removal that closes the channel ([`drop_removed`]) closes the direct path
//! too.
//!
//! An open channel is held to control's seven days as a new one is: once no
//! admin has vouched for this machine's view for that long, it is closed
//! ([`ChannelLapse`]), whatever the hub keeps up or to itself.
//!
//! Reconnects back off exponentially with full jitter (0.5 s doubling to 30 s,
//! reset after a connection that lasted a minute). A hub restart — every
//! deploy — closes the socket with 1012; channels die with it and devices
//! re-handshake, which costs one round trip.
//!
//! State is saved after anything that changes it, and the replay guard is
//! saved *before* a handshake reply leaves, so a crash cannot make a replayed
//! first message acceptable.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use droppen_proto::frame::Frame;
use droppen_proto::identity::MachineIdentity;
use droppen_proto::noise::ReplayGuard;
use serde_json::Value;
use tokio::sync::{mpsc, Semaphore};
use tokio_util::sync::CancellationToken;

use lapse::{ChannelLapse, Clock};
use super::bridge::Loopback;
use super::state::{self, AgentState};
use super::{bridge, direct, hub, load_or_create, relays, rotation, streams, AgentFiles, StagedSeed, CHAIN_V3_FEATURE, POLICY_FEATURE, ROTATE_FEATURE};
use droppen_instance::paths::Paths;
use droppen_base::time::now_ms_u64;

mod admit;
mod alerts;
mod connection;
mod lapse;
mod local;
mod mail;

pub use connection::{enabled, start, LinkEnv, LinkHost, Running};
#[cfg(test)]
pub(super) use connection::run;
#[cfg(test)]
pub(super) use connection::test_shared;
pub(super) use admit::{expire_pending, on_channel_frame};
pub(super) use alerts::raise_alarm;
pub(super) use lapse::{drop_ended, drop_removed};
pub(super) use local::standing_of;

/// The close of a handshake this agent took but could not save the device
/// of (a device not on its record yet is let in only once it is): the page
/// says the computer cannot save, rather than retrying blind.
pub const AGENT_UNSAVED: u16 = 4507;
/// The close of a channel nobody vouched for in time: a handshake refused
/// as stale, and an open channel whose control lapsed ([`ChannelLapse`]).
pub const CHANNEL_STALE: u16 = 4412;
/// How long an open channel waits at most before it looks at its control's
/// lapse again: its deadline is wall-clock time, and a timer may sleep
/// through a suspended computer.
const LAPSE_POLL: Duration = Duration::from_secs(10 * 60);
/// The hub's close once it committed a renewal of this device's identity key
/// (`docs/host-identity-rotation.md` §3.5): sign in with the new key.
pub const ROTATED: u16 = 4005;
pub(super) struct Shared {
    pub(super) paths: Paths,
    /// This instance's agent files, of `paths`.
    pub(super) files: AgentFiles,
    /// The server's push channels: the VAPID renewal, and the account alerts.
    pub(super) host: Arc<dyn LinkHost>,
    /// Mailed machine keys this agent could not judge yet (the chain had not
    /// caught up with their commitment or sender): tried again as it does.
    deferred_mail: Mutex<Vec<Value>>,
    pub(super) identity: Arc<MachineIdentity>,
    loopback: Arc<Loopback>,
    /// The encrypted streams' writer ([`super::streams`]).
    sync: super::streams::Handle,
    /// Shared with the streams' writer, which seals only under machine keys
    /// this chain committed ([`super::streams::KeyCheck`]).
    pub(super) state: Arc<Mutex<AgentState>>,
    guard: Mutex<ReplayGuard>,
    pub(super) cancel: CancellationToken,
    /// Direct paths on (`DROPPEN_AGENT_DIRECT`), and the peers they may hold at once.
    direct: bool,
    peers: Arc<Semaphore>,
    /// When a recovered device's self-activation this agent held back (too
    /// early by its own clock) may be taken: the chain is asked for again then.
    held_until: Mutex<Option<u64>>,
    /// Bumped whenever the chain advanced, wherever from ([`admit::chain_moved`]):
    /// the hub connection and every relay connection ([`super::relays`])
    /// close the channels of devices that may no longer control this machine.
    pub(super) chain_version: tokio::sync::watch::Sender<u64>,
    /// Every open channel's control lapse ([`ChannelLapse`]): told of each
    /// attestation as it arrives ([`admit::take_attestation`]), before a newer one
    /// from the same admin can replace it in the state.
    pub(super) lapses: Mutex<Vec<std::sync::Weak<Mutex<ChannelLapse>>>>,
    /// The clock every channel's control lapse, and a management request's
    /// twelve hours, are judged by ([`Clock`]).
    pub(super) clock: Clock,
    /// A test's hook right after a handshake's admission, its state lock let
    /// go: where an attestation arriving then would have slipped past a
    /// channel whose lapse was registered only later.
    #[cfg(test)]
    pub(super) after_admission: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// The hub connection's control sender, while it is up.
    pub(super) hub_text: Mutex<Option<mpsc::UnboundedSender<String>>>,
    /// The account's relays (`None`: `DROPPEN_AGENT_RELAYS=0`).
    pub(super) relays: Mutex<Option<super::relays::Handle>>,
    /// Whether the hub connection is up, since when, and why it last failed
    /// (the local API's `GET /api/cloud`).
    pub(super) health: Mutex<Health>,
    /// Renewing this device's identity key ([`super::rotation`]).
    pub(super) rotation: super::rotation::Rotation,
    /// Restarts the link in this process once a renewed key is in place.
    pub(super) restart: super::rotation::Restart,
    /// Other hosts' live copies (when the aggregator runs), read for their display names.
    pub(super) live: Option<Arc<droppen_aggregator::live::LiveCopies>>,
    /// Known device names (`d-…` UA labels from `/v1/me` and `m-…` names from `live`), kept so removed devices stay named.
    pub(super) device_names: Arc<Mutex<std::collections::BTreeMap<String, String>>>,
}

/// The hub connection as the local API reports it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Health {
    /// Signed in to the hub right now.
    pub connected: bool,
    /// Since when (ms) it has been connected, or not; `0` before the first try.
    pub since_ms: u64,
    /// Why the last connection failed or ended, in words.
    pub error: Option<String>,
    /// The hub refused this machine's sign-in (it says "removed", or will not
    /// have it otherwise): retried with backoff, never taken as a removal —
    /// only this machine's verified chain removes it.
    pub refused: Option<String>,
}

impl Shared {
    pub(super) fn save(&self) {
        if let Err(error) = self.try_save() {
            tracing::error!(%error, "cannot save the agent state");
        }
    }

    /// [`Shared::save`], its failure returned: for a step that must not go
    /// on unless the state it relies on is on disk. If `state.json` on disk
    /// was replaced by a newer enrollment or removed, stops this stale link so
    /// it never retries writes against newer state.
    pub(super) fn try_save(&self) -> Result<(), String> {
        let result = {
            let st = self.state.lock().expect("agent state");
            st.save_checked(&self.files)
        };
        match result {
            Ok(()) => Ok(()),
            Err(state::SaveError::Stale(message)) => {
                tracing::error!(%message, "agent state on disk was superseded or removed; stopping stale hub link");
                self.cancel.cancel();
                Err(message)
            }
            Err(state::SaveError::Io(message)) => Err(message),
        }
    }

    fn set_health(&self, connected: bool, error: Option<String>) {
        let mut health = self.health.lock().expect("health");
        if health.connected != connected || health.since_ms == 0 {
            health.since_ms = now_ms_u64();
        }
        health.connected = connected;
        if connected {
            health.error = None;
            health.refused = None;
        } else if error.is_some() {
            health.error = error;
        }
    }
}

/// Open channels: `ch` → (the device it was authorised for, the static key
/// it opened the channel with, its inbound frames).
pub(super) type Routes = HashMap<u32, (String, [u8; 32], mpsc::UnboundedSender<Frame>)>;

/// Channels opened and waiting for the device's first message: `ch` → (the
/// device, when it opened). Per connection, and bounded: a relay is not
/// trusted not to open channels without end ([`on_channel_frame`]).
pub(super) type Pending = HashMap<u32, (String, Instant)>;
/// At most this many channels wait on one connection; more are refused (4409)…
const MAX_PENDING: usize = 256;
/// …and none for longer than this (then it is refused, 4408).
const PENDING_FOR: Duration = Duration::from_secs(30);

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use futures_util::{SinkExt, StreamExt};
    use droppen_proto::bridge::{RequestHead, ResponseHead};
    use droppen_proto::chain::{Action, Attestation, ChainError, Entry, Signer};
    use droppen_proto::channel::Session;
    use droppen_proto::direct::{Admission, Admit};
    use droppen_proto::driver::Channel;
    use droppen_proto::frame::Frame;
    use droppen_proto::handshake;
    use droppen_proto::mux::{Role, StreamClass};
    use droppen_proto::noise::{Binding, RekeyPolicy};
    use droppen_proto::path::DirectBinding;
    use serde_json::{json, Value};
    use tokio::sync::mpsc;
    use tokio_tungstenite::tungstenite::Message;
    use tokio_util::sync::CancellationToken;

    use super::admit::*;
    use super::alerts::*;
    use super::connection::*;
    use super::lapse::*;
    use super::local::*;
    use super::mail::*;
    use super::*;
    use super::admit::ChainErrorExt;
    use droppen_proto::chain::{genesis_draft, recovery_keys, ChainClock, ChainState, DeviceInfo, RecoveryKey, RecoveryKeys};
    use droppen_proto::identity::{fingerprint, MachineIdentity};

    /// An account — genesis (d-1, recovery words) → add d-2 → add m-1 — the
    /// hub's view of it, and this machine enrolled in it.
    struct Account {
        d1: MachineIdentity,
        rk: RecoveryKeys,
        hub: ChainState,
        shared: Arc<Shared>,
        /// Every `CLOSE` the agent sent a device that [`connect`]ed: `(ch, code)`.
        heard_closes: Arc<Mutex<Vec<(u32, u16)>>>,
        _dir: tempfile::TempDir,
    }

    fn info(id: &str, k: &MachineIdentity) -> DeviceInfo {
        DeviceInfo {
            id: id.into(),
            sign_key: k.sign_public(),
            dh_key: k.dh_public(),
            full: true,
        }
    }

    fn account() -> Account {
        account_with(super::super::streams::Handle::detached())
    }

    /// [`account`], its streams' writer events going to `sync`.
    fn account_with(sync: super::super::streams::Handle) -> Account {
        account_at(sync, "127.0.0.1:9".parse().unwrap())
    }

    /// [`account_with`], its loopback server at `loopback`.
    fn account_at(sync: super::super::streams::Handle, loopback: std::net::SocketAddr) -> Account {
        account_on(sync, loopback, Clock::wall(), Arc::new(NoHost))
    }

    /// [`account`], the push keys and the phone's alerts asked of `host`.
    fn hosted_account(host: Arc<dyn LinkHost>) -> Account {
        account_on(super::super::streams::Handle::detached(), "127.0.0.1:9".parse().unwrap(), Clock::wall(), host)
    }

    /// [`account`], its channels' control lapse judged by tokio's clock
    /// ([`Clock::tokio`]). Under `start_paused`, a lapse comes when the test
    /// moves that clock past it, however long the work before it took.
    fn clocked_account() -> Account {
        account_on(super::super::streams::Handle::detached(), "127.0.0.1:9".parse().unwrap(), Clock::tokio(), Arc::new(NoHost))
    }

    /// [`account`], its channels' control lapse judged by a clock the test
    /// moves by hand ([`Clock::manual`]), and that clock's offset.
    fn manual_account() -> (Account, Arc<std::sync::atomic::AtomicU64>) {
        let offset = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let a = account_on(super::super::streams::Handle::detached(), "127.0.0.1:9".parse().unwrap(), Clock::manual(offset.clone()), Arc::new(NoHost));
        (a, offset)
    }

    /// [`account_at`], its channels' control lapse judged by `clock`, its push
    /// keys and alerts asked of `host`.
    fn account_on(sync: super::super::streams::Handle, loopback: std::net::SocketAddr, clock: Clock, host: Arc<dyn LinkHost>) -> Account {
        let ak = MachineIdentity::from_seed(&[1; 32]);
        let d1 = MachineIdentity::from_seed(&[2; 32]);
        let d2 = MachineIdentity::from_seed(&[3; 32]);
        let machine = MachineIdentity::from_seed(&[4; 32]);
        let rk = recovery_keys(&[7; 16]);
        let genesis = genesis_draft(
            "a-1",
            ak.sign_public(),
            info("d-1", &d1),
            Some(RecoveryKey::new(&rk.signing, "a-1", &ak.sign_public())),
            1_000,
        )
        .sign(ak.signing_key());
        let mut hub = ChainState::verify(std::slice::from_ref(&genesis), None, &mut ChainClock::history()).unwrap();
        let mut entries = vec![genesis];
        for action in [Action::AddDevice(info("d-2", &d2)), Action::AddMachine(machine.info("m-1"))] {
            let e = hub.draft(Signer::Device("d-1".into()), action, 2_000).sign(d1.signing_key());
            hub.apply(&e, &mut ChainClock::history()).unwrap();
            entries.push(e);
        }
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::for_instance(dir.path().to_path_buf(), "agentlink");
        // Its databases exist, as a started server's do: a test whose host
        // reads them on the runtime would otherwise create them there, on
        // first use, holding up everything else on its one thread for as long
        // as the disk takes to commit every schema step.
        droppen_instance::db::at(paths.instance_db());
        droppen_instance::db::at(paths.config_db());
        let mut st = AgentState::enrolling("wss://hub.example", "a-1", "m-1", fingerprint(&ak.sign_public()), clock.now_ms());
        assert!(st.absorb(&entries, clock.now_ms()).error.is_none());
        let guard = st.replay_guard(clock.now_ms());
        let shared = Arc::new(Shared {
            files: AgentFiles::of(&paths),
            host,
            paths,
            deferred_mail: Mutex::new(Vec::new()),
            identity: Arc::new(machine),
            loopback: Arc::new(Loopback::new(loopback, "test".into())),
            sync,
            state: Arc::new(Mutex::new(st)),
            guard: Mutex::new(guard),
            cancel: CancellationToken::new(),
            direct: false,
            peers: Arc::new(Semaphore::new(1)),
            held_until: Mutex::new(None),
            chain_version: tokio::sync::watch::channel(0).0,
            lapses: Mutex::new(Vec::new()),
            clock,
            after_admission: Mutex::new(None),
            hub_text: Mutex::new(None),
            relays: Mutex::new(None),
            health: Mutex::new(Health::default()),
            rotation: super::super::rotation::Rotation::new(),
            restart: super::super::rotation::no_restart(),
            live: None,
            device_names: Arc::new(Mutex::new(std::collections::BTreeMap::new())),
        });
        Account {
            d1,
            rk,
            hub,
            shared,
            heard_closes: Arc::default(),
            _dir: dir,
        }
    }

    /// A batch that fails half-way: d-2 removed, a thief joining with the
    /// recovery words, then an entry with a spoiled signature.
    fn half_bad_batch(a: &mut Account) -> Vec<Entry> {
        let thief = MachineIdentity::from_seed(&[9; 32]);
        let rm = a
            .hub
            .draft(Signer::Device("d-1".into()), Action::RemoveDevice("d-2".into()), 3_000)
            .sign(a.d1.signing_key());
        a.hub.apply(&rm, &mut ChainClock::history()).unwrap();
        let join = a
            .hub
            .draft(Signer::Recovery, Action::RecoveryJoin(info("d-thief", &thief)), 4_000)
            .sign(&a.rk.signing);
        a.hub.apply(&join, &mut ChainClock::history()).unwrap();
        let mut bogus = a
            .hub
            .draft(Signer::Device("d-1".into()), Action::RemoveMachine("m-1".into()), 5_000)
            .sign(a.d1.signing_key());
        bogus.signature[0] ^= 1;
        vec![rm, join, bogus]
    }

    /// What acting on every entry that took effect means, checked after a
    /// batch that stopped half-way: d-2's open channel closed (4403), both
    /// changes alerted, and the state saved with them.
    fn assert_acted_on(a: &Account, routes: &Routes, out: &mut mpsc::UnboundedReceiver<Frame>) {
        assert!(routes.is_empty(), "the removed device's channel is gone");
        let mut closed = Vec::new();
        while let Ok(frame) = out.try_recv() {
            if let Frame::Close { ch, code, .. } = frame {
                closed.push((ch, code));
            }
        }
        assert!(closed.contains(&(7, 4403)), "{closed:?}");
        assert_eq!(
            a.shared.state.lock().unwrap().changes.iter().map(|a| a.what.clone()).collect::<Vec<_>>(),
            vec![
                "device d-2 was removed by d-1".to_string(),
                "device d-thief is coming back with the recovery words".to_string()
            ]
        );
        let saved = AgentState::load(&a.shared.files).unwrap().unwrap();
        let chain = saved.chain.as_ref().unwrap();
        assert_eq!(chain.seq(), 4, "saved through the join");
        assert!(chain.device_record("d-thief").is_some() && chain.device("d-2").is_none());
    }

    fn routes_with_d2() -> Routes {
        let (tx, rx) = mpsc::unbounded_channel();
        std::mem::forget(rx);
        HashMap::from([(7, ("d-2".to_string(), d2().dh_public(), tx))])
    }

    // ---- the policy's wiring --------------------------------------------

    /// d-2's keys in [`account`].
    fn d2() -> MachineIdentity {
        MachineIdentity::from_seed(&[3; 32])
    }

    /// A device of [`policy_account`] that neither runs AI nor manages the account.
    fn d3() -> MachineIdentity {
        MachineIdentity::from_seed(&[5; 32])
    }

    /// Entries d-1 signs for `actions`, applied to the hub's view and taken
    /// by this agent's state — and nothing else acted on (no channel closed),
    /// as when a stream races the chain change.
    fn take(a: &mut Account, actions: Vec<Action>) -> Vec<Entry> {
        let entries: Vec<Entry> = actions
            .into_iter()
            .map(|action| {
                let e = a.hub.draft(Signer::Device("d-1".into()), action, 3_000).sign(a.d1.signing_key());
                a.hub.apply(&e, &mut ChainClock::history()).unwrap();
                e
            })
            .collect();
        let absorbed = a.shared.state.lock().unwrap().absorb(&entries, now_ms_u64());
        assert!(absorbed.error.is_none(), "{:?}", absorbed.error);
        entries
    }

    /// `device` (keys `key`) vouches for this agent's chain head, `age_ms` ago.
    fn attest(a: &Account, device: &str, key: &MachineIdentity, age_ms: u64) {
        let att = Attestation::create(&a.hub, device, key.signing_key(), a.shared.clock.now_ms() - age_ms);
        assert!(a.shared.state.lock().unwrap().attest(att));
    }

    /// [`account`] plus d-3, a device that neither runs AI nor manages the
    /// account (v2 `AddDevice{full: false}`).
    fn policy_account() -> Account {
        let mut a = account();
        let k = d3();
        let plain = DeviceInfo {
            id: "d-3".into(),
            sign_key: k.sign_public(),
            dh_key: k.dh_public(),
            full: false,
        };
        take(&mut a, vec![Action::AddDevice(plain)]);
        a
    }

    /// Open a channel to this agent as `device` (keys `key`) on `ch`, carried
    /// the way the hub carries it: the device's end, or the codes the agent
    /// refused it with.
    async fn connect(a: &Account, key: &MachineIdentity, device: &str, ch: u32, routes: &mut Routes) -> Result<Channel, Vec<(u32, u16)>> {
        let binding = Binding {
            account: "a-1".into(),
            device: device.into(),
            machine: "m-1".into(),
        };
        let mut initiator = droppen_proto::noise::Initiator::new(key.dh(), &a.shared.identity.dh_public(), &binding).unwrap();
        let (chain_seq, chain_head) = {
            let st = a.shared.state.lock().unwrap();
            let chain = st.chain.as_ref().unwrap();
            (chain.seq(), chain.head())
        };
        let body = handshake::HelloBody {
            chain_seq,
            chain_head,
            entries: Vec::new(),
            client: Vec::new(),
        };
        let hello = initiator.write_hello(a.shared.clock.now_ms(), &body.encode().unwrap()).unwrap();
        let (out_tx, mut out_rx) = mpsc::unbounded_channel();
        let (text_tx, _text_rx) = mpsc::unbounded_channel();
        accept(&a.shared, ch, device.into(), &hello, routes, &out_tx, &text_tx);
        let reply = match out_rx.try_recv() {
            Ok(Frame::Data { payload, .. }) if routes.contains_key(&ch) => payload,
            Ok(first) => {
                let mut closed = closes(&mut out_rx);
                if let Frame::Close { ch, code, .. } = first {
                    closed.insert(0, (ch, code));
                }
                return Err(closed);
            }
            Err(_) => return Err(Vec::new()),
        };
        let (transport, _) = initiator.read_reply(&reply, RekeyPolicy::default(), a.shared.clock.now_ms()).unwrap();
        let session = Session::new(ch, transport, Role::Initiator);
        let (to_device, from_agent) = mpsc::unbounded_channel();
        let (device_out, mut device_frames) = mpsc::unbounded_channel();
        let (channel, _incoming) = Channel::spawn(session, from_agent, device_out);
        let heard = a.heard_closes.clone();
        tokio::spawn(async move {
            while let Some(frame) = out_rx.recv().await {
                if let Frame::Close { ch, code, .. } = &frame {
                    heard.lock().unwrap().push((*ch, *code));
                }
                if to_device.send(frame).is_err() {
                    break;
                }
            }
        });
        let agent = routes.get(&ch).unwrap().2.clone();
        tokio::spawn(async move {
            while let Some(frame) = device_frames.recv().await {
                if agent.send(frame).is_err() {
                    break;
                }
            }
        });
        Ok(channel)
    }

    /// One rpc over `channel`: the answer's status and JSON body, or `None`
    /// when nothing answered (the stream closed without a head, or two
    /// seconds passed).
    async fn rpc(channel: &Channel, method: &str, path: &str, body: &[u8]) -> Option<(u16, Value)> {
        rpc_held(channel, method, path, body, Duration::ZERO).await
    }

    /// [`rpc`], its body and `End` held back for `hold` after the stream opened.
    async fn rpc_held(channel: &Channel, method: &str, path: &str, body: &[u8], hold: Duration) -> Option<(u16, Value)> {
        use droppen_proto::bridge::{message, Kind, MessageReader};
        use droppen_proto::driver::StreamEvent;
        let head = RequestHead {
            method: method.into(),
            path: path.into(),
            headers: Vec::new(),
        };
        let mut stream = channel.open(StreamClass::Rpc, &head.encode().unwrap()).await.ok()?;
        tokio::time::sleep(hold).await;
        if !body.is_empty() {
            let _ = stream.send(&message(Kind::Binary, body)).await;
        }
        let _ = stream.send(&message(Kind::End, &[])).await;
        let mut reader = MessageReader::new();
        let (mut status, mut out) = (None, Vec::new());
        loop {
            match tokio::time::timeout(Duration::from_secs(2), stream.recv()).await {
                Ok(Some(StreamEvent::Data(data))) => {
                    reader.push(&data);
                    while let Ok(Some((kind, payload))) = reader.next_message() {
                        match kind {
                            Kind::Head => status = Some(ResponseHead::decode(&payload).unwrap().status),
                            _ => out.extend_from_slice(&payload),
                        }
                    }
                }
                Ok(Some(StreamEvent::Closed(_)) | None) => break,
                Err(_) => return None,
            }
        }
        Some((status?, serde_json::from_slice(&out).unwrap_or(Value::Null)))
    }

    /// Where each device stands for the admin-only routes, as this agent's
    /// own chain says now: an admin with a twelve-hour-fresh view, an admin
    /// whose view nobody vouched for in twelve hours, a device that is no
    /// admin. (`standing()` answering admin and fresh for everybody would
    /// hand every device the posture routes.)
    #[test]
    fn standing_is_read_from_this_agents_chain_and_attestations() {
        use bridge::Local as _;
        let a = policy_account();
        let local = AgentLocal::new(a.shared.clone(), Arc::new(Mutex::new(ChannelLapse::new("d-1"))));
        assert_eq!(
            (local.standing("d-1").admin, local.standing("d-1").view),
            (true, bridge::View::Stale),
            "nobody vouched yet"
        );
        attest(&a, "d-2", &d2(), 13 * 60 * 60 * 1000);
        assert_eq!(
            local.standing("d-1").view,
            bridge::View::Stale,
            "a view vouched for thirteen hours ago is stale for management"
        );
        attest(&a, "d-2", &d2(), 0);
        assert_eq!(
            (local.standing("d-1").admin, local.standing("d-1").view),
            (true, bridge::View::Fresh)
        );
        assert!(!local.standing("d-3").admin, "a device that does not manage the account");
        assert!(!local.standing("d-9").admin, "a device the chain does not name");
        a.shared.state.lock().unwrap().chain = None;
        assert_eq!(
            local.standing("d-1"),
            bridge::Standing {
                admin: false,
                view: bridge::View::Stale,
                controls: false,
            }
        );
    }

    /// The agent's own routes, compared whole: `/rh/info`, `/rh/display-name`
    /// and `/rh/machine-key`, each refusal, and a route it does not have.
    #[tokio::test]
    async fn the_agents_own_routes_answer_in_their_documented_shapes() {
        use bridge::Local as _;
        let mut a = policy_account();
        let key = [7u8; 32];
        take(
            &mut a,
            vec![Action::KeyEpochs(droppen_proto::chain::KeyCommits {
                user: None,
                machines: vec![(
                    "m-1".into(),
                    droppen_proto::chain::KeyCommit {
                        epoch: 0,
                        hash: droppen_proto::chain::machine_key_commit("a-1", "m-1", 0, &key),
                    },
                )],
            })],
        );
        let local = AgentLocal::new(a.shared.clone(), Arc::new(Mutex::new(ChannelLapse::new("d-1"))));
        let info = {
            let st = a.shared.state.lock().unwrap();
            json!({
                "displayName": st.display_name, "hostname": droppen_http::hostname(), "mkEpoch": st.mk_epoch, "machine": "m-1",
                "alarms": st.alarms, "controllers": st.controllers(),
            })
        };
        assert_eq!(local.handle("d-1", "GET", "/rh/info", b"").await, (200, info));
        let forbidden = json!({"error": "forbidden", "message": "only a current full device of the account may do this"});
        assert_eq!(local.handle("d-3", "POST", "/rh/display-name", b"{}").await, (403, forbidden.clone()));
        assert_eq!(local.handle("d-3", "POST", "/rh/machine-key", b"{}").await, (403, forbidden));
        let bad = |message: &str| (400, json!({"error": "bad_request", "message": message}));
        assert_eq!(local.handle("d-1", "POST", "/rh/display-name", b"nope").await, bad("JSON expected"));
        let long = json!({"name": "x".repeat(65)}).to_string();
        assert_eq!(
            local.handle("d-1", "POST", "/rh/display-name", long.as_bytes()).await,
            bad("a name is at most 64 characters, none of them control characters")
        );
        assert_eq!(local.handle("d-1", "POST", "/rh/display-name", br#"{"name":5}"#).await, bad("name must be a string or null"));
        assert_eq!(
            local.handle("d-1", "POST", "/rh/display-name", br#"{"name":"study"}"#).await,
            (200, json!({"displayName": "study"}))
        );
        assert_eq!(
            local.handle("d-1", "POST", "/rh/display-name", br#"{"name":null}"#).await,
            (200, json!({"displayName": null}))
        );
        assert_eq!(local.handle("d-1", "POST", "/rh/machine-key", b"nope").await, bad("JSON expected"));
        assert_eq!(local.handle("d-1", "POST", "/rh/machine-key", b"{}").await, bad("{epoch, key (64 hex)} expected"));
        let held = a.shared.state.lock().unwrap().mk_epoch;
        let offer = |epoch: u32, key: &[u8; 32], reencrypt: bool| json!({"epoch": epoch, "key": droppen_base::text::hex(key), "reencrypt": reencrypt}).to_string();
        assert_eq!(
            local.handle("d-1", "POST", "/rh/machine-key", offer(1, &key, false).as_bytes()).await,
            (409, json!({"error": "uncommitted", "message": "the chain commits no such content key epoch (yet): sync and attest, then retry", "mkEpoch": held}))
        );
        assert_eq!(
            local.handle("d-1", "POST", "/rh/machine-key", offer(0, &[8; 32], false).as_bytes()).await,
            (409, json!({"error": "key_mismatch", "message": "not the key the chain committed for that epoch", "mkEpoch": held}))
        );
        assert_eq!(
            local.handle("d-1", "POST", "/rh/machine-key", offer(0, &key, false).as_bytes()).await,
            (200, json!({"mkEpoch": 0, "changed": true}))
        );
        assert_eq!(
            local.handle("d-1", "POST", "/rh/machine-key", offer(0, &key, true).as_bytes()).await,
            (200, json!({"mkEpoch": 0, "changed": false, "reencrypt": true}))
        );
        assert_eq!(
            local.handle("d-1", "POST", "/rh/machine-key", offer(0, &key, false).as_bytes()).await,
            (200, json!({"mkEpoch": 0, "changed": false, "reencrypt": false}))
        );
        assert_eq!(
            local.handle("d-1", "GET", "/rh/nope", b"").await,
            (404, json!({"error": "not_found", "message": "no such agent route"}))
        );
    }

    /// The 412's `reason` follows the freshness check: an admin vouching for a
    /// head beyond this agent's view makes it `behind`; once this agent takes
    /// a different entry at that seq, the same vouching conflicts with its
    /// view: `fork`.
    #[test]
    fn standing_tells_a_view_behind_from_a_fork() {
        use bridge::Local as _;
        let mut a = policy_account();
        let local = AgentLocal::new(a.shared.clone(), Arc::new(Mutex::new(ChannelLapse::new("d-1"))));
        let mut ahead = a.hub.clone();
        let theirs = ahead
            .draft(Signer::Device("d-1".into()), Action::RemoveDevice("d-3".into()), 3_001)
            .sign(a.d1.signing_key());
        ahead.apply(&theirs, &mut ChainClock::history()).unwrap();
        let vouched = Attestation::create(&ahead, "d-2", d2().signing_key(), now_ms_u64());
        assert!(a.shared.state.lock().unwrap().attest(vouched), "kept: catching up will tell");
        assert_eq!(local.standing("d-1").view, bridge::View::Behind);
        // The same removal, drafted a moment apart: another entry at that seq.
        take(&mut a, vec![Action::RemoveDevice("d-3".into())]);
        assert_ne!(a.hub.head(), ahead.head());
        assert_eq!(local.standing("d-1").view, bridge::View::Fork, "this view took another entry there");
    }

    /// Checklist item 12 end to end, through a channel this agent accepted:
    /// the bridge refuses a posture route to a device that is not an admin
    /// (403 `limited_device`) and to an admin whose view is older than twelve
    /// hours (412 `stale`), before anything reaches loopback or the agent's
    /// own routes; what uses the computer goes on.
    #[tokio::test]
    async fn the_bridge_refuses_posture_routes_by_this_agents_own_view() {
        let mut a = policy_account();
        take(
            &mut a,
            vec![Action::SetAccept {
                host: "m-1".into(),
                from: droppen_proto::chain::Accept::All,
            }],
        );
        attest(&a, "d-2", &d2(), 13 * 60 * 60 * 1000);
        let mut routes = Routes::new();
        let admin = connect(&a, &a.d1, "d-1", 1, &mut routes)
            .await
            .expect("an admin, vouched for within seven days");
        let plain = connect(&a, &d3(), "d-3", 2, &mut routes).await.expect("a device this host accepts");
        let name = br#"{"name":"study"}"#;
        let (status, body) = rpc(&plain, "POST", "/rh/display-name", name).await.expect("an answer");
        assert_eq!((status, body["error"].as_str()), (403, Some("limited_device")));
        let (status, body) = rpc(&plain, "POST", "/api/server/self-upgrade", b"")
            .await
            .expect("an answer, not loopback's");
        assert_eq!((status, body["error"].as_str()), (403, Some("limited_device")));
        let (status, body) = rpc(&admin, "POST", "/rh/display-name", name).await.expect("an answer");
        assert_eq!(
            (status, body["error"].as_str(), body["reason"].as_str()),
            (412, Some("stale"), Some("stale")),
            "an admin whose view is 13 hours old"
        );
        let (status, _) = rpc(&plain, "GET", "/rh/info", b"").await.expect("an answer");
        assert_eq!(status, 200, "what uses the computer goes on");
        attest(&a, "d-2", &d2(), 0);
        let (status, body) = rpc(&admin, "POST", "/rh/display-name", name).await.expect("an answer");
        assert_eq!((status, body["displayName"].as_str()), (200, Some("study")), "a fresh admin");
        assert_eq!(a.shared.state.lock().unwrap().display_name.as_deref(), Some("study"));
    }

    /// While this computer renews its push keys with its identity key
    /// (`rotation.push_renew`, until the push keys are renewed), a device
    /// asking over a channel for the push key, or subscribing against it, is
    /// answered 503 `push_renewing` — not handed the key about to be
    /// replaced, which its page would keep as current — and nothing reaches
    /// the server; once they are renewed, the request reaches it again.
    #[tokio::test]
    async fn the_push_key_is_not_handed_out_while_it_is_renewed() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        // The local server: hands out the push key it holds, and counts the requests.
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = server.local_addr().unwrap();
        let reached = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen = reached.clone();
        tokio::spawn(async move {
            while let Ok((mut tcp, _)) = server.accept().await {
                let seen = seen.clone();
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    let mut buf = [0u8; 4096];
                    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                        match tcp.read(&mut buf).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => request.extend_from_slice(&buf[..n]),
                        }
                    }
                    let line = String::from_utf8_lossy(&request).lines().next().unwrap_or_default().to_string();
                    seen.lock().unwrap().push(line);
                    let body = r#"{"publicKey":"KEY-IN-USE"}"#;
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = tcp.write_all(reply.as_bytes()).await;
                });
            }
        });
        let a = account_at(super::super::streams::Handle::detached(), addr);
        attest(&a, "d-2", &d2(), 0);
        let mut routes = Routes::new();
        let admin = connect(&a, &a.d1, "d-1", 1, &mut routes).await.expect("an admin");
        // A renewed identity key was taken: the push keys follow it.
        a.shared.state.lock().unwrap().rotation.push_renew = true;
        let (status, body) = rpc(&admin, "GET", "/api/push/vapid", b"").await.expect("an answer");
        assert_eq!(
            (status, body["error"].as_str()),
            (503, Some("push_renewing")),
            "the key about to be replaced is not handed out: {body}"
        );
        let subscription = br#"{"endpoint":"https://push.example/x","keys":{"p256dh":"p","auth":"a"}}"#;
        let (status, body) = rpc(&admin, "POST", "/api/push/subscriptions", subscription).await.expect("an answer");
        assert_eq!((status, body["error"].as_str()), (503, Some("push_renewing")), "{body}");
        assert!(reached.lock().unwrap().is_empty(), "nothing reached the server: {:?}", reached.lock().unwrap());
        // Renewed: the page gets the key.
        a.shared.state.lock().unwrap().rotation.push_renew = false;
        let (status, body) = rpc(&admin, "GET", "/api/push/vapid", b"").await.expect("an answer");
        assert_eq!((status, body["publicKey"].as_str()), (200, Some("KEY-IN-USE")));
        assert_eq!(*reached.lock().unwrap(), vec!["GET /api/push/vapid HTTP/1.1".to_string()]);
    }

    /// The link's host as the renewal test drives it: its first `refuse`
    /// renewals fail (as the push store's write does when the state database
    /// refuses it), the rest succeed, and it counts both.
    struct RenewingHost(Mutex<Renewals>);

    /// What [`RenewingHost`] still refuses, and has refused and renewed.
    struct Renewals {
        refuse: usize,
        refused: usize,
        renewed: usize,
    }

    impl RenewingHost {
        fn refusing(refuse: usize) -> Arc<Self> {
            Arc::new(Self(Mutex::new(Renewals {
                refuse,
                refused: 0,
                renewed: 0,
            })))
        }

        /// (refused, renewed) so far.
        fn tries(&self) -> (usize, usize) {
            let renewals = self.0.lock().unwrap();
            (renewals.refused, renewals.renewed)
        }
    }

    impl LinkHost for RenewingHost {
        fn renew_push_keys<'a>(&'a self, _paths: &'a Paths) -> futures_util::future::BoxFuture<'a, std::io::Result<usize>> {
            let mut renewals = self.0.lock().unwrap();
            let answer = if renewals.refuse > 0 {
                renewals.refuse -= 1;
                renewals.refused += 1;
                Err(std::io::Error::other("refused (test)"))
            } else {
                renewals.renewed += 1;
                Ok(0)
            };
            Box::pin(async move { answer })
        }

        fn account_change(&self, _paths: Arc<Paths>, _title: String, _body: String) {}
    }

    /// A renewal of the push keys that fails is tried again while the link
    /// runs, after a back-off — not only at the next start, the push key
    /// refused until then — and `push_renew` clears once it is done. That the
    /// server's host renews the VAPID keypair, and fails when the state
    /// database refuses the write, is `app`'s
    /// `the_push_link_host_renews_the_vapid_keys_and_fails_when_refused`.
    #[tokio::test(start_paused = true)]
    async fn the_push_keys_are_renewed_again_after_a_failure_without_a_restart() {
        let host = RenewingHost::refusing(1);
        let a = hosted_account(host.clone());
        a.shared.state.lock().unwrap().rotation.push_renew = true;
        let task = tokio::spawn(renew_push(a.shared.clone()));
        // The first try fails.
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(a.shared.state.lock().unwrap().rotation.push_renew);
        assert_eq!(host.tries(), (1, 0), "refused once, nothing renewed");
        // Without a restart: tried again, renewed, noted done.
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert!(
            !a.shared.state.lock().unwrap().rotation.push_renew,
            "not tried again: the push key stays refused until the next start"
        );
        assert_eq!(host.tries(), (1, 1), "a new push key");
        assert!(!AgentState::load(&a.shared.files).unwrap().unwrap().rotation.push_renew, "saved");
        tokio::time::timeout(Duration::from_secs(1), task).await.expect("done").unwrap();
    }

    /// A device whose handshake this agent accepts is recorded
    /// among those that ever opened a channel — in the state saved before the
    /// reply leaves, and the status stream told — and one it refuses is not.
    #[tokio::test]
    async fn an_accepted_handshake_records_the_device_and_a_refused_one_does_not() {
        use super::super::streams::Event;
        let (sync, mut events) = super::super::streams::Handle::captured();
        let mut a = account_with(sync);
        let k = d3();
        let plain = DeviceInfo {
            id: "d-3".into(),
            sign_key: k.sign_public(),
            dh_key: k.dh_public(),
            full: false,
        };
        take(&mut a, vec![Action::AddDevice(plain)]);
        attest(&a, "d-2", &d2(), 0);
        let ids = |a: &Account| controller_ids(&a.shared.state.lock().unwrap());
        let told = |events: &mut mpsc::UnboundedReceiver<Event>| {
            std::iter::from_fn(|| events.try_recv().ok())
                .filter(|e| matches!(e, Event::Controllers))
                .count()
        };
        let mut routes = Routes::new();
        let refused = connect(&a, &k, "d-3", 1, &mut routes).await.err().expect("this host accepts admins only");
        assert_eq!(refused, vec![(1, 4401)]);
        assert!(ids(&a).is_empty(), "a refused handshake opened nothing");
        assert_eq!(told(&mut events), 0);

        let _open = connect(&a, &a.d1, "d-1", 2, &mut routes).await.expect("an admin");
        assert_eq!(ids(&a), vec!["d-1".to_string()]);
        let saved = AgentState::load(&a.shared.files).unwrap().unwrap();
        assert_eq!(controller_ids(&saved), vec!["d-1".to_string()], "saved with the replay guard");
        let record = saved.controllers().unwrap();
        assert_eq!((record.from, record.seq), (0, 3), "whole since enrollment, at this agent's chain");
        assert_eq!(told(&mut events), 1, "the status is told");
        let _again = connect(&a, &a.d1, "d-1", 3, &mut routes).await.expect("again");
        assert_eq!(told(&mut events), 0, "a device seen before is nothing new");
    }

    /// The ids of the devices `st` recorded as having opened a channel.
    fn controller_ids(st: &AgentState) -> Vec<String> {
        st.controllers().unwrap().devices.into_iter().map(|d| d.id).collect()
    }

    /// Make the next save of `a`'s state fail (its file's place taken by a
    /// directory), or let it succeed again.
    fn break_saves(a: &Account, broken: bool) {
        let path = a.shared.files.state();
        if broken {
            let _ = std::fs::remove_file(&path);
            std::fs::create_dir_all(path.join("in-the-way")).unwrap();
        } else {
            std::fs::remove_dir_all(&path).unwrap();
        }
    }

    /// The handshake is saved before its reply leaves: a
    /// device new to the record whose save fails is refused — no reply, no
    /// route, its note taken back so the next try saves again — and never
    /// gets in without being on disk. One already on record gets in whatever
    /// the disk does: a full disk locks nobody out.
    #[tokio::test]
    async fn a_new_device_whose_state_cannot_be_saved_is_refused_and_one_on_record_is_not() {
        use super::super::streams::Event;
        let (sync, mut events) = super::super::streams::Handle::captured();
        let a = account_with(sync);
        attest(&a, "d-2", &d2(), 0);
        let told = |events: &mut mpsc::UnboundedReceiver<Event>| {
            std::iter::from_fn(|| events.try_recv().ok())
                .filter(|e| matches!(e, Event::Controllers))
                .count()
        };
        let mut routes = Routes::new();
        break_saves(&a, true);
        let refused = connect(&a, &a.d1, "d-1", 1, &mut routes).await.err().expect("not saved, not let in");
        assert_eq!(refused, vec![(1, AGENT_UNSAVED)]);
        assert!(routes.is_empty());
        assert!(controller_ids(&a.shared.state.lock().unwrap()).is_empty(), "taken back: the next try saves again");
        assert_eq!(told(&mut events), 0, "nothing new to say");
        break_saves(&a, false);
        let _open = connect(&a, &a.d1, "d-1", 2, &mut routes).await.expect("saved, let in");
        assert_eq!(controller_ids(&AgentState::load(&a.shared.files).unwrap().unwrap()), vec!["d-1".to_string()]);
        assert_eq!(told(&mut events), 1, "the status is told once it is saved");
        break_saves(&a, true);
        let _again = connect(&a, &a.d1, "d-1", 3, &mut routes)
            .await
            .expect("on record: let in, the disk notwithstanding");
        break_saves(&a, false);
    }

    /// A first handshake message from `device` (keys `key`) as the device's
    /// side writes it for the hub or a relay, at this agent's chain head.
    fn hub_hello(a: &Account, key: &MachineIdentity, device: &str) -> Vec<u8> {
        let binding = Binding {
            account: "a-1".into(),
            device: device.into(),
            machine: "m-1".into(),
        };
        let mut initiator = droppen_proto::noise::Initiator::new(key.dh(), &a.shared.identity.dh_public(), &binding).unwrap();
        let (chain_seq, chain_head) = {
            let st = a.shared.state.lock().unwrap();
            let chain = st.chain.as_ref().unwrap();
            (chain.seq(), chain.head())
        };
        let body = handshake::HelloBody {
            chain_seq,
            chain_head,
            entries: Vec::new(),
            client: Vec::new(),
        };
        initiator.write_hello(now_ms_u64(), &body.encode().unwrap()).unwrap()
    }

    /// Handshakes from a device new to the record arriving
    /// at once — on the hub link and two direct paths, which run side by
    /// side — while saves fail: none gets in, and none leaves it noted. The
    /// note, the save and the taking back are one step under the state's
    /// lock, so "on the record already" is never another handshake's note
    /// that did not reach the disk.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_handshakes_of_a_new_device_while_saves_fail_let_it_in_on_none() {
        let a = account();
        attest(&a, "d-1", &a.d1, 0);
        break_saves(&a, true);
        let start = Arc::new(std::sync::Barrier::new(3));
        let mut direct = Vec::new();
        for _ in 0..2 {
            let (shared, start) = (a.shared.clone(), start.clone());
            let (bind, hello) = direct_hello(&a, &d2(), "d-2");
            direct.push(tokio::task::spawn_blocking(move || {
                start.wait();
                matches!(LinkAdmit { shared }.admit("d-2", &bind, &hello), Admission::Open { .. })
            }));
        }
        let hub = {
            let (shared, start) = (a.shared.clone(), start.clone());
            let hello = hub_hello(&a, &d2(), "d-2");
            tokio::task::spawn_blocking(move || {
                start.wait();
                hub_attempt(&shared, 9, "d-2", &hello)
            })
        };
        for task in direct {
            assert!(!task.await.unwrap(), "no direct path for it");
        }
        assert_eq!(hub.await.unwrap(), (false, vec![(9, AGENT_UNSAVED)]), "no channel on the hub either: 4507");
        assert!(controller_ids(&a.shared.state.lock().unwrap()).is_empty(), "noted nowhere");
        break_saves(&a, false);
        let (bind, hello) = direct_hello(&a, &d2(), "d-2");
        assert!(matches!(LinkAdmit { shared: a.shared.clone() }.admit("d-2", &bind, &hello), Admission::Open { .. }), "saved: in");
    }

    /// One hub (or relay) handshake on `ch`, as [`on_channel_frame`] runs
    /// it: whether a channel opened, and the closes the agent sent.
    fn hub_attempt(shared: &Arc<Shared>, ch: u32, device: &str, hello: &[u8]) -> (bool, Vec<(u32, u16)>) {
        let (out_tx, mut out_rx) = mpsc::unbounded_channel();
        let (text_tx, _text_rx) = mpsc::unbounded_channel();
        let mut routes = Routes::new();
        accept(shared, ch, device.into(), hello, &mut routes, &out_tx, &text_tx);
        (!routes.is_empty(), closes(&mut out_rx))
    }

    /// The race, made to happen every time: a hub handshake from a device new
    /// to the record is held between noting it and saving it (a test hook in
    /// [`AgentState::record_controller`]) while saves fail, and a direct
    /// handshake from the same device comes in then. Were the note and the
    /// save two steps, the second would see the first's note, take the device
    /// for one on the saved record and let it in while the first is refused
    /// and takes its note back — on neither disk nor memory, yet in. It waits
    /// for the first to finish, and is refused the same way.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_handshake_held_between_note_and_save_hides_its_note_from_a_concurrent_one() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let a = account();
        attest(&a, "d-1", &a.d1, 0);
        // Both hellos first: writing one reads the state, which the held handshake keeps.
        let hello = hub_hello(&a, &d2(), "d-2");
        let (bind, direct) = direct_hello(&a, &d2(), "d-2");
        let (noted_tx, noted_rx) = std::sync::mpsc::channel::<()>();
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        let (first, go_rx) = (AtomicBool::new(true), Mutex::new(go_rx));
        a.shared.state.lock().unwrap().between_note_and_save = Some(Arc::new(move || {
            if first.swap(false, Ordering::SeqCst) {
                noted_tx.send(()).unwrap();
                go_rx.lock().unwrap().recv().unwrap();
            }
        }));
        break_saves(&a, true);
        let hub = {
            let shared = a.shared.clone();
            tokio::task::spawn_blocking(move || hub_attempt(&shared, 9, "d-2", &hello))
        };
        noted_rx.recv_timeout(Duration::from_secs(5)).expect("the hub handshake noted d-2 and is held before its save");
        let (done_tx, done_rx) = std::sync::mpsc::channel::<bool>();
        let second = {
            let shared = a.shared.clone();
            tokio::task::spawn_blocking(move || {
                let open = matches!(LinkAdmit { shared }.admit("d-2", &bind, &direct), Admission::Open { .. });
                done_tx.send(open).unwrap();
            })
        };
        assert!(
            done_rx.recv_timeout(Duration::from_millis(300)).is_err(),
            "the direct handshake cannot see (or act on) the held one's unsaved note: it waits"
        );
        go_tx.send(()).unwrap();
        assert_eq!(hub.await.unwrap(), (false, vec![(9, AGENT_UNSAVED)]), "the hub handshake: refused, 4507");
        assert!(!done_rx.recv_timeout(Duration::from_secs(5)).unwrap(), "the direct one: refused too");
        second.await.unwrap();
        assert!(controller_ids(&a.shared.state.lock().unwrap()).is_empty(), "noted nowhere");
        a.shared.state.lock().unwrap().between_note_and_save = None;
        break_saves(&a, false);
    }

    /// A direct hello from `device` (keys `key`) as the device's side writes
    /// it, on a made-up DataChannel binding, at this agent's chain head.
    fn direct_hello(a: &Account, key: &MachineIdentity, device: &str) -> (DirectBinding, Vec<u8>) {
        let bind = DirectBinding {
            binding: Binding {
                account: "a-1".into(),
                device: device.into(),
                machine: "m-1".into(),
            },
            relay_hash: [1; 32],
            nonce: [2; 32],
            device_fp: [3; 32],
            agent_fp: [4; 32],
        };
        let machine_dh = a.shared.identity.dh_public();
        let mut initiator = droppen_proto::noise::Initiator::with_prologue(key.dh(), &machine_dh, &bind.prologue().unwrap()).unwrap();
        let (chain_seq, chain_head) = {
            let st = a.shared.state.lock().unwrap();
            let chain = st.chain.as_ref().unwrap();
            (chain.seq(), chain.head())
        };
        let body = handshake::HelloBody {
            chain_seq,
            chain_head,
            entries: Vec::new(),
            client: Vec::new(),
        };
        (bind, initiator.write_hello(a.shared.clock.now_ms(), &body.encode().unwrap()).unwrap())
    }

    /// A device admitted on a DataChannel is
    /// recorded and saved before the reply leaves, like on the hub or a
    /// relay; a device new to the record whose save fails is refused (and
    /// the status told nothing), one already on record is not.
    #[tokio::test]
    async fn a_direct_admission_records_the_device_and_a_new_one_that_cannot_be_saved_is_refused() {
        use super::super::streams::Event;
        let (sync, mut events) = super::super::streams::Handle::captured();
        let a = account_with(sync);
        attest(&a, "d-1", &a.d1, 0);
        let told = |events: &mut mpsc::UnboundedReceiver<Event>| {
            std::iter::from_fn(|| events.try_recv().ok())
                .filter(|e| matches!(e, Event::Controllers))
                .count()
        };
        let admit = LinkAdmit { shared: a.shared.clone() };
        break_saves(&a, true);
        let (bind, hello) = direct_hello(&a, &d2(), "d-2");
        assert!(
            matches!(admit.admit("d-2", &bind, &hello), Admission::Refused { reply: None, .. }),
            "not saved, not let in"
        );
        assert!(controller_ids(&a.shared.state.lock().unwrap()).is_empty(), "taken back");
        assert_eq!(told(&mut events), 0, "nothing saved, nothing to say");
        break_saves(&a, false);
        let (bind, hello) = direct_hello(&a, &d2(), "d-2");
        assert!(matches!(admit.admit("d-2", &bind, &hello), Admission::Open { .. }), "an admin, saved");
        assert_eq!(
            controller_ids(&AgentState::load(&a.shared.files).unwrap().unwrap()),
            vec!["d-2".to_string()],
            "on disk by the time the reply is handed back"
        );
        assert_eq!(told(&mut events), 1, "the status is told, once saved");
        break_saves(&a, true);
        let (bind, hello) = direct_hello(&a, &d2(), "d-2");
        assert!(
            matches!(admit.admit("d-2", &bind, &hello), Admission::Open { .. }),
            "on record: let in, the disk notwithstanding"
        );
        break_saves(&a, false);
    }

    /// "Who may control me" holds for open channels: a chain change closes
    /// the channel of every device this machine no longer accepts control
    /// from — a device the policy does not name, an admin demoted — not only
    /// of devices the chain removed. An admin's channel stays.
    #[tokio::test]
    async fn a_chain_change_closes_the_channels_of_devices_that_may_no_longer_control_this_machine() {
        let mut a = policy_account();
        take(
            &mut a,
            vec![Action::SetAdmin {
                id: "d-2".into(),
                admin: false,
            }],
        );
        let (tx, rx) = mpsc::unbounded_channel();
        std::mem::forget(rx);
        let mut routes: Routes = HashMap::from([
            (1, ("d-1".to_string(), a.d1.dh_public(), tx.clone())),
            (2, ("d-2".to_string(), d2().dh_public(), tx.clone())),
            (3, ("d-3".to_string(), d3().dh_public(), tx)),
        ]);
        let (out_tx, mut out_rx) = mpsc::unbounded_channel();
        drop_removed(&a.shared, &mut routes, &out_tx);
        let mut closed = closes(&mut out_rx);
        closed.sort();
        assert_eq!(
            closed,
            vec![(2, 4403), (3, 4403)],
            "the demoted admin and the device the policy does not name"
        );
        assert_eq!(routes.keys().copied().collect::<Vec<_>>(), vec![1], "the admin's channel stays");
    }

    /// Every stream re-checks, on this agent's chain now, that the device may
    /// still control this machine — not merely that it is still a device: a
    /// stream that races the chain change (its channel not swept yet) from an
    /// admin demoted under an admins-only policy is not served.
    #[tokio::test]
    async fn each_stream_rechecks_that_the_device_may_still_control_this_machine() {
        let mut a = policy_account();
        attest(&a, "d-1", &a.d1, 0);
        let mut routes = Routes::new();
        let channel = connect(&a, &d2(), "d-2", 4, &mut routes).await.expect("an admin");
        let (status, _) = rpc(&channel, "GET", "/rh/info", b"").await.expect("served while it may control");
        assert_eq!(status, 200);
        take(
            &mut a,
            vec![Action::SetAdmin {
                id: "d-2".into(),
                admin: false,
            }],
        );
        assert!(routes.contains_key(&4), "the channel is not swept yet");
        assert!(
            a.shared.state.lock().unwrap().chain.as_ref().unwrap().device("d-2").is_some(),
            "still a device"
        );
        assert_eq!(
            rpc(&channel, "GET", "/rh/info", b"").await,
            None,
            "not served once it may no longer control"
        );
    }

    /// Open channel `ch` as `device` the way the hub's connection or a
    /// relay's hands it on: whether it was let in, and the codes it was
    /// refused with.
    fn open_via(a: &Account, key: &MachineIdentity, device: &str, ch: u32, relay: bool) -> (bool, Vec<(u32, u16)>) {
        let (mut routes, mut pending) = (Routes::new(), Pending::new());
        let (out_tx, mut out_rx) = mpsc::unbounded_channel();
        let (text_tx, _text_rx) = mpsc::unbounded_channel();
        let frames = [
            Frame::Open { ch, peer: device.into() },
            Frame::Data {
                ch,
                payload: hello(a, key, device, Vec::new()),
            },
        ];
        for frame in frames {
            if relay {
                on_channel_frame(&a.shared, frame, &mut routes, &mut pending, &out_tx, &text_tx);
            } else {
                on_frame(&a.shared, frame, &mut routes, &mut pending, &out_tx, &text_tx);
            }
        }
        (routes.contains_key(&ch), closes(&mut out_rx))
    }

    /// `docs/host-identity-rotation.md` §3.4 rule 10: a
    /// renewal pause is an overlay on who may control a host. While one that
    /// removes m-1←d-3 is open, d-3's open channel is closed (and its next
    /// stream not served), and a new one is refused on the hub's path and on
    /// a relay's alike; once it is completed — or another one cancelled — d-3
    /// is let in again. Every check is droppen-proto's `may_control` (and the
    /// handshake's), so the overlay holds everywhere at once.
    #[tokio::test]
    async fn a_renewal_pause_closes_and_refuses_a_paused_controller_until_it_ends() {
        use droppen_proto::chain::{Accept, PausePhase};
        let mut a = policy_account();
        take(
            &mut a,
            vec![Action::SetAccept {
                host: "m-1".into(),
                from: Accept::Devices(vec!["d-3".into()]),
            }],
        );
        attest(&a, "d-1", &a.d1, 0);
        let mut routes = Routes::new();
        let channel = connect(&a, &d3(), "d-3", 4, &mut routes).await.expect("m-1 accepts d-3");
        assert_eq!(served(&channel).await, Some(200));
        assert!(open_via(&a, &d3(), "d-3", 5, false).0, "the hub's path lets it in");
        assert!(open_via(&a, &d3(), "d-3", 6, true).0, "a relay's path lets it in");
        let pause = |op: u8, phase: PausePhase, removals: Vec<(String, Vec<String>)>| Action::RenewalPause {
            op: [op; 16],
            phase,
            removals,
        };
        let removing_d3 = || vec![("m-1".to_string(), vec!["d-3".to_string()])];
        // The pause starts.
        take(&mut a, vec![pause(1, PausePhase::Start, removing_d3())]);
        attest(&a, "d-1", &a.d1, 0);
        {
            let st = a.shared.state.lock().unwrap();
            let chain = st.chain.as_ref().unwrap();
            assert_eq!(chain.paused_edges("m-1"), vec!["d-3".to_string()]);
            assert_eq!(chain.base_accept("m-1"), Accept::Devices(vec!["d-3".into()]), "the base is untouched");
        }
        // The open channel: its next stream is not served, and the chain's
        // change closes it.
        assert_eq!(served(&channel).await, None, "not served while paused");
        let (out_tx, mut out_rx) = mpsc::unbounded_channel();
        drop_removed(&a.shared, &mut routes, &out_tx);
        match out_rx.try_recv() {
            Ok(Frame::Close { ch, code, reason }) => {
                assert_eq!((ch, code), (4, 4403));
                assert_eq!(reason, PAUSED_REASON, "said as a pause, not a narrowing");
            }
            other => panic!("{other:?}"),
        }
        assert!(routes.is_empty());
        // New ones: refused on both paths.
        for (ch, relay) in [(7, false), (8, true)] {
            let (let_in, closed) = open_via(&a, &d3(), "d-3", ch, relay);
            assert!(!let_in && closed.contains(&(ch, 4401)), "relay {relay}: {closed:?}");
        }
        // Completed: let in again, on both paths, and served.
        take(&mut a, vec![pause(1, PausePhase::Completed, Vec::new())]);
        attest(&a, "d-1", &a.d1, 0);
        assert!(a.shared.state.lock().unwrap().chain.as_ref().unwrap().paused_edges("m-1").is_empty());
        assert!(open_via(&a, &d3(), "d-3", 9, false).0 && open_via(&a, &d3(), "d-3", 10, true).0);
        let channel = connect(&a, &d3(), "d-3", 11, &mut routes).await.expect("in again");
        assert_eq!(served(&channel).await, Some(200));
        // Cancelled: the same.
        take(&mut a, vec![pause(2, PausePhase::Start, removing_d3())]);
        attest(&a, "d-1", &a.d1, 0);
        assert!(!open_via(&a, &d3(), "d-3", 12, true).0, "paused again");
        take(&mut a, vec![pause(2, PausePhase::Cancelled, Vec::new())]);
        attest(&a, "d-1", &a.d1, 0);
        assert!(open_via(&a, &d3(), "d-3", 13, false).0 && open_via(&a, &d3(), "d-3", 14, true).0);
    }

    // ---- control lapses on open channels too ----------------------------

    const SEVEN_DAYS: u64 = droppen_proto::chain::CONTROL_FRESHNESS_MS;

    async fn served(channel: &Channel) -> Option<u16> {
        rpc(channel, "GET", "/rh/info", b"").await.map(|(status, _)| status)
    }

    /// An open channel is held to control's seven days as a new one is: once
    /// no admin has vouched for this machine's view for that long, the agent
    /// closes it (4412) — however long the hub keeps the connection up and
    /// a removal to itself — and a new one is refused.
    #[tokio::test(start_paused = true)]
    async fn an_open_channel_closes_once_no_admin_vouched_for_this_view_in_seven_days() {
        let a = clocked_account();
        attest(&a, "d-1", &a.d1, SEVEN_DAYS - 1_500);
        let mut routes = Routes::new();
        let channel = connect(&a, &d2(), "d-2", 4, &mut routes).await.expect("fresh enough to open");
        assert_eq!(served(&channel).await, Some(200));
        // The paused clock moves on 2.5 s: past a lapse that was 1.5 s off.
        tokio::time::sleep(Duration::from_millis(2_500)).await;
        assert_eq!(*a.heard_closes.lock().unwrap(), vec![(4, CHANNEL_STALE)], "closed once its seven days ran out");
        assert_eq!(served(&channel).await, None, "nothing is served on it");
        drop_ended(&mut routes);
        assert!(!routes.contains_key(&4), "its route goes with it");
        assert_eq!(
            connect(&a, &d2(), "d-2", 5, &mut routes).await.err(),
            Some(vec![(5, CHANNEL_STALE)]),
            "nor on a new one"
        );
    }

    /// An admin vouching again before the seven days are out keeps an open
    /// channel going.
    #[tokio::test(start_paused = true)]
    async fn a_newer_attestation_keeps_an_open_channel_going() {
        let a = clocked_account();
        attest(&a, "d-1", &a.d1, SEVEN_DAYS - 1_500);
        let mut routes = Routes::new();
        let channel = connect(&a, &d2(), "d-2", 4, &mut routes).await.expect("fresh enough to open");
        attest(&a, "d-1", &a.d1, 0);
        // The paused clock moves on 2.5 s: past a lapse that was 1.5 s off.
        tokio::time::sleep(Duration::from_millis(2_500)).await;
        assert!(a.heard_closes.lock().unwrap().is_empty());
        assert_eq!(served(&channel).await, Some(200));
    }

    /// The head moving on before an admin vouches for the new one does not
    /// end an open channel (the last word was about a view this one
    /// extends); a new channel still needs exactly this head vouched for.
    #[tokio::test]
    async fn the_head_moving_on_before_an_admin_vouches_for_it_does_not_close_an_open_channel() {
        let mut a = account();
        attest(&a, "d-1", &a.d1, 0);
        let mut routes = Routes::new();
        let channel = connect(&a, &d2(), "d-2", 4, &mut routes).await.expect("fresh");
        take(&mut a, vec![Action::SetRecoveryKey(None)]);
        a.shared.chain_version.send_modify(|v| *v += 1);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(served(&channel).await, Some(200), "still served");
        assert!(a.heard_closes.lock().unwrap().is_empty());
        assert_eq!(
            connect(&a, &d2(), "d-2", 5, &mut routes).await.err(),
            Some(vec![(5, CHANNEL_STALE)]),
            "a new channel needs this very head vouched for"
        );
    }

    /// A chain change that takes away the word an open channel's control
    /// stood on — the admin who vouched is one no longer — closes it then,
    /// not when that word would have run out.
    #[tokio::test]
    async fn a_chain_change_that_takes_away_the_word_an_open_channel_stood_on_closes_it() {
        let mut a = account();
        attest(&a, "d-1", &a.d1, 0);
        let mut routes = Routes::new();
        let channel = connect(&a, &d2(), "d-2", 4, &mut routes).await.expect("fresh");
        // d-2, the sole admin now, may still control this machine; nobody whose word counts has vouched.
        take(
            &mut a,
            vec![Action::SetAdmin {
                id: "d-1".into(),
                admin: false,
            }],
        );
        a.shared.chain_version.send_modify(|v| *v += 1);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(*a.heard_closes.lock().unwrap(), vec![(4, CHANNEL_STALE)]);
        assert_eq!(served(&channel).await, None);
    }

    /// `device`'s lapse on the agent's state now, worked out afresh or on top
    /// of what `lapse` knew.
    fn lapse_at(a: &Account, lapse: &mut ChannelLapse) -> Option<u64> {
        let st = a.shared.state.lock().unwrap();
        lapse.update(&st, a.shared.clock.now_ms());
        lapse.at()
    }

    /// Whose word counts for an open channel, and until when: a current
    /// admin's other than the device's own, dated no further ahead than the
    /// skew; of this head, or of an earlier one if it was given before this
    /// agent moved past it — and an admin's later word that does not count
    /// does not take back the one before.
    #[test]
    fn an_open_channel_counts_the_words_that_vouch_for_this_view() {
        let mut a = account();
        let mut d2_lapse = ChannelLapse::new("d-2");
        assert_eq!(lapse_at(&a, &mut d2_lapse), None, "nobody vouched");
        attest(&a, "d-1", &a.d1, 1_000);
        let d1_at = a.shared.state.lock().unwrap().attestations["d-1"].time_ms;
        assert_eq!(lapse_at(&a, &mut d2_lapse), Some(d1_at + SEVEN_DAYS));
        assert_eq!(
            lapse_at(&a, &mut ChannelLapse::new("d-1")),
            None,
            "its own word does not count while another admin's could"
        );
        let future = Attestation::create(&a.hub, "d-2", d2().signing_key(), now_ms_u64() + 10 * 60 * 1000);
        assert!(a.shared.state.lock().unwrap().attest(future));
        assert_eq!(lapse_at(&a, &mut ChannelLapse::new("d-1")), None, "nor a word dated too far ahead");
        let at_n = a.hub.clone();
        take(&mut a, vec![Action::SetRecoveryKey(None)]);
        assert_eq!(
            lapse_at(&a, &mut ChannelLapse::new("d-2")),
            Some(d1_at + SEVEN_DAYS),
            "a word on the head before, given before this agent moved past it"
        );
        // This agent took the next entry an hour ago; d-1, held back at the old head, vouches for it afresh.
        {
            let mut st = a.shared.state.lock().unwrap();
            let next = st.chain.as_ref().unwrap().seq();
            let mut seen = st.clock.first_seen().clone();
            seen.insert(next, now_ms_u64() - 60 * 60 * 1000);
            st.clock.restore(seen);
            assert!(st.attest(Attestation::create(&at_n, "d-1", a.d1.signing_key(), now_ms_u64())));
        }
        assert_eq!(
            lapse_at(&a, &mut ChannelLapse::new("d-2")),
            None,
            "a fresh word about a head this agent had moved past counts for nothing"
        );
        assert_eq!(lapse_at(&a, &mut d2_lapse), Some(d1_at + SEVEN_DAYS), "and does not take back d-1's word before");
        // d-1 vouches for a head the hub has not served this machine.
        let ahead = a
            .hub
            .draft(Signer::Device("d-1".into()), Action::SetRecoveryKey(None), 4_000)
            .sign(a.d1.signing_key());
        a.hub.apply(&ahead, &mut ChainClock::history()).unwrap();
        attest(&a, "d-1", &a.d1, 0);
        assert_eq!(lapse_at(&a, &mut ChannelLapse::new("d-2")), None, "a word from beyond this view extends nothing");
        assert_eq!(lapse_at(&a, &mut d2_lapse), Some(d1_at + SEVEN_DAYS), "nor takes anything back");
    }

    /// A sole admin's own word counts for the head it was the sole admin at,
    /// even once a second admin joined: pairing one does not end its
    /// channels before the new one vouches.
    #[test]
    fn a_sole_admins_own_word_counts_for_the_head_it_was_sole_at() {
        let mut a = account();
        take(
            &mut a,
            vec![Action::SetAdmin {
                id: "d-2".into(),
                admin: false,
            }],
        );
        attest(&a, "d-1", &a.d1, 1_000);
        let d1_at = a.shared.state.lock().unwrap().attestations["d-1"].time_ms;
        let mut d1_lapse = ChannelLapse::new("d-1");
        assert_eq!(lapse_at(&a, &mut d1_lapse), Some(d1_at + SEVEN_DAYS), "the sole admin's own word");
        take(
            &mut a,
            vec![Action::SetAdmin {
                id: "d-2".into(),
                admin: true,
            }],
        );
        assert_eq!(
            lapse_at(&a, &mut ChannelLapse::new("d-1")),
            Some(d1_at + SEVEN_DAYS),
            "still: it was the sole admin at the head it vouched for"
        );
        attest(&a, "d-1", &a.d1, 0);
        assert_eq!(
            lapse_at(&a, &mut ChannelLapse::new("d-1")),
            None,
            "its word on the head where it is one of two does not count"
        );
        assert_eq!(lapse_at(&a, &mut d1_lapse), Some(d1_at + SEVEN_DAYS), "nor takes back the one before");
    }

    #[test]
    fn a_channel_looks_at_its_lapse_again_just_after_it_or_every_ten_minutes() {
        assert_eq!(lapse_wait(Some(105), 100), Duration::from_millis(6));
        assert_eq!(lapse_wait(Some(100), 200), Duration::from_millis(1));
        assert_eq!(lapse_wait(Some(u64::MAX), 0), LAPSE_POLL);
        assert_eq!(lapse_wait(None, 0), Duration::ZERO);
    }

    /// A sole admin's renewal, then its first word
    /// on the head where a second admin joined (which does not count, and
    /// replaces the renewal in the state), reaching this agent before the
    /// channel heard of the chain change: the renewal is the channel's all
    /// the same — kept as it arrived — and the channel stays open past its
    /// first word's seven days.
    #[tokio::test(start_paused = true)]
    async fn a_renewal_replaced_before_the_channel_looked_still_keeps_it_open() {
        let mut a = clocked_account();
        // The link's clock runs ahead of the wall's by more than an
        // attestation's skew: the renewal, dated by it, counts only as that
        // clock judges it ([`take_attestation`]).
        tokio::time::advance(Duration::from_millis(2 * droppen_proto::chain::ATTESTATION_SKEW_MS)).await;
        take(
            &mut a,
            vec![Action::SetAdmin {
                id: "d-2".into(),
                admin: false,
            }],
        );
        attest(&a, "d-1", &a.d1, SEVEN_DAYS - 1_500);
        let mut routes = Routes::new();
        let channel = connect(&a, &a.d1, "d-1", 4, &mut routes).await.expect("the sole admin's own word");
        // Frames as the hub relays them.
        let relayed = |a: &Account, att: Attestation| {
            let (out, _) = mpsc::unbounded_channel();
            let (text, _) = mpsc::unbounded_channel();
            let frame = Frame::Attest {
                ch: 0,
                attestation: att.encode(),
            };
            on_frame(&a.shared, frame, &mut Routes::new(), &mut Pending::new(), &out, &text);
        };
        // It renews (still the sole admin)…
        relayed(&a, Attestation::create(&a.hub, "d-1", a.d1.signing_key(), a.shared.clock.now_ms()));
        // …pairs a second admin, and vouches for that head, before the channel heard of the change.
        take(
            &mut a,
            vec![Action::SetAdmin {
                id: "d-2".into(),
                admin: true,
            }],
        );
        relayed(&a, Attestation::create(&a.hub, "d-1", a.d1.signing_key(), a.shared.clock.now_ms()));
        a.shared.chain_version.send_modify(|v| *v += 1);
        // The paused clock moves on 2.5 s: past a lapse that was 1.5 s off.
        tokio::time::sleep(Duration::from_millis(2_500)).await;
        assert!(a.heard_closes.lock().unwrap().is_empty(), "{:?}", a.heard_closes.lock().unwrap());
        assert_eq!(served(&channel).await, Some(200), "open past its first word's seven days");
    }

    /// Third look: a renewal arriving right after a handshake's
    /// admission — before the channel's own task ran, and replaced at once by
    /// a word that does not count — still reaches the channel: its lapse was
    /// seeded and registered under the admission's state lock.
    #[tokio::test(start_paused = true)]
    async fn a_renewal_arriving_just_after_admission_reaches_the_channel() {
        let mut a = clocked_account();
        take(
            &mut a,
            vec![Action::SetAdmin {
                id: "d-2".into(),
                admin: false,
            }],
        );
        attest(&a, "d-1", &a.d1, SEVEN_DAYS - 1_500);
        let renewal = Attestation::create(&a.hub, "d-1", a.d1.signing_key(), a.shared.clock.now_ms());
        let pairing = a
            .hub
            .draft(
                Signer::Device("d-1".into()),
                Action::SetAdmin {
                    id: "d-2".into(),
                    admin: true,
                },
                3_000,
            )
            .sign(a.d1.signing_key());
        a.hub.apply(&pairing, &mut ChainClock::history()).unwrap();
        let replacing = Attestation::create(&a.hub, "d-1", a.d1.signing_key(), a.shared.clock.now_ms());
        let shared = a.shared.clone();
        *a.shared.after_admission.lock().unwrap() = Some(Box::new(move || {
            assert!(take_attestation(&shared, renewal));
            assert!(shared.state.lock().unwrap().absorb(std::slice::from_ref(&pairing), shared.clock.now_ms()).error.is_none());
            assert!(take_attestation(&shared, replacing));
        }));
        let mut routes = Routes::new();
        let channel = connect(&a, &a.d1, "d-1", 4, &mut routes).await.expect("the sole admin's own word");
        a.shared.chain_version.send_modify(|v| *v += 1);
        // The paused clock moves on 2.5 s: past a lapse that was 1.5 s off.
        tokio::time::sleep(Duration::from_millis(2_500)).await;
        assert!(a.heard_closes.lock().unwrap().is_empty(), "{:?}", a.heard_closes.lock().unwrap());
        assert_eq!(served(&channel).await, Some(200), "open past its first word's seven days");
    }

    /// Third look: a channel that ended leaves the lapse registry
    /// then, not only once an attestation arrives.
    #[tokio::test(start_paused = true)]
    async fn an_ended_channel_leaves_the_lapse_registry() {
        let a = clocked_account();
        attest(&a, "d-1", &a.d1, SEVEN_DAYS - 1_500);
        let mut routes = Routes::new();
        let channel = connect(&a, &d2(), "d-2", 4, &mut routes).await.expect("fresh enough to open");
        assert_eq!(served(&channel).await, Some(200));
        assert_eq!(a.shared.lapses.lock().unwrap().len(), 1);
        // The paused clock moves on 2.5 s: past a lapse that was 1.5 s off.
        tokio::time::sleep(Duration::from_millis(2_500)).await;
        assert_eq!(*a.heard_closes.lock().unwrap(), vec![(4, CHANNEL_STALE)]);
        assert!(a.shared.lapses.lock().unwrap().is_empty(), "gone with its channel");
    }

    /// A request's standing judges the channel's control lapse by the link's
    /// clock ([`AgentLocal`]): past it, the device controls nothing.
    #[test]
    fn a_requests_standing_judges_the_lapse_by_the_links_clock() {
        use super::super::bridge::Local;
        let (a, offset) = manual_account();
        attest(&a, "d-1", &a.d1, SEVEN_DAYS - 1_500);
        let mut lapse = ChannelLapse::new("d-2");
        assert!(lapse_at(&a, &mut lapse).is_some());
        let local = AgentLocal::new(a.shared.clone(), Arc::new(Mutex::new(lapse)));
        assert!(local.standing("d-2").controls, "1.5 s before its lapse");
        offset.store(2_500, std::sync::atomic::Ordering::SeqCst);
        assert!(!local.standing("d-2").controls, "1 s past it");
    }

    /// Each stream on an open channel is judged on its lapse by the link's
    /// clock: one opened past it closes the channel (4412) before anything
    /// answers it. On tokio's paused clock, which the link's does not follow:
    /// the channel's own look at its lapse, a timer, comes due only once
    /// nothing else is left to run, so it cannot be what closes the channel
    /// first.
    #[tokio::test(start_paused = true)]
    async fn a_stream_opened_past_the_lapse_closes_the_channel() {
        let (a, offset) = manual_account();
        attest(&a, "d-1", &a.d1, SEVEN_DAYS - 1_500);
        let mut routes = Routes::new();
        let channel = connect(&a, &d2(), "d-2", 4, &mut routes).await.expect("fresh enough to open");
        assert_eq!(served(&channel).await, Some(200));
        // The link's clock moves on 2.5 s: past a lapse that was 1.5 s off.
        offset.store(2_500, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(served(&channel).await, None, "nothing is served on it");
        while a.heard_closes.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(*a.heard_closes.lock().unwrap(), vec![(4, CHANNEL_STALE)]);
    }

    /// A direct hello is admitted by the link's clock: with it ahead of the
    /// wall's by more than an attestation's skew, an admin's word given by
    /// it just now still lets a device in.
    #[tokio::test]
    async fn a_direct_hello_is_admitted_by_the_links_clock() {
        let (a, offset) = manual_account();
        offset.store(2 * droppen_proto::chain::ATTESTATION_SKEW_MS, std::sync::atomic::Ordering::SeqCst);
        attest(&a, "d-1", &a.d1, 0);
        let admit = LinkAdmit { shared: a.shared.clone() };
        let (bind, hello) = direct_hello(&a, &d2(), "d-2");
        assert!(matches!(admit.admit("d-2", &bind, &hello), Admission::Open { .. }));
    }

    /// Third look (optional): who was the sole admin as of a seq is
    /// worked out once, and kept with the entry's hash.
    #[test]
    fn the_sole_admin_as_of_a_seq_is_worked_out_once() {
        let mut a = account();
        take(
            &mut a,
            vec![Action::SetAdmin {
                id: "d-2".into(),
                admin: false,
            }],
        );
        attest(&a, "d-1", &a.d1, 1_000);
        let vouched = a.shared.state.lock().unwrap().attestations["d-1"].seq;
        take(
            &mut a,
            vec![Action::SetAdmin {
                id: "d-2".into(),
                admin: true,
            }],
        );
        assert!(lapse_at(&a, &mut ChannelLapse::new("d-1")).is_some());
        let st = a.shared.state.lock().unwrap();
        let known = st.sole_admins.lock().unwrap();
        let (hash, sole) = known.get(&vouched).expect("worked out for the seq it vouched for");
        assert_eq!(sole.as_deref(), Some("d-1"));
        assert_eq!(Some(*hash), st.chain.as_ref().unwrap().hash_at(vouched));
    }

    /// A sole admin pairing a second admin keeps every open channel of its
    /// own: pairing one must not end its channels before the new admin
    /// vouches.
    #[tokio::test]
    async fn a_sole_admin_pairing_a_second_admin_keeps_its_open_channels() {
        let mut a = account();
        take(
            &mut a,
            vec![Action::SetAdmin {
                id: "d-2".into(),
                admin: false,
            }],
        );
        attest(&a, "d-1", &a.d1, 0);
        let mut routes = Routes::new();
        let channel = connect(&a, &a.d1, "d-1", 4, &mut routes).await.expect("the sole admin's own word");
        take(
            &mut a,
            vec![Action::SetAdmin {
                id: "d-2".into(),
                admin: true,
            }],
        );
        a.shared.chain_version.send_modify(|v| *v += 1);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(served(&channel).await, Some(200));
        // It vouches for the new head (where its word no longer counts), and the chain moves on again.
        attest(&a, "d-1", &a.d1, 0);
        take(&mut a, vec![Action::SetRecoveryKey(None)]);
        a.shared.chain_version.send_modify(|v| *v += 1);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(served(&channel).await, Some(200));
        assert!(a.heard_closes.lock().unwrap().is_empty());
    }

    /// A hub that holds one honest admin back at an old head
    /// and forwards its fresh words about it cannot keep an open channel
    /// going past seven days from the last word given before this agent
    /// moved on.
    #[tokio::test(start_paused = true)]
    async fn fresh_words_about_a_head_this_agent_moved_past_do_not_keep_a_channel_open() {
        let mut a = clocked_account();
        attest(&a, "d-1", &a.d1, SEVEN_DAYS - 1_500);
        let at_n = a.hub.clone();
        let mut routes = Routes::new();
        let channel = connect(&a, &d2(), "d-2", 4, &mut routes).await.expect("fresh enough to open");
        take(&mut a, vec![Action::SetRecoveryKey(None)]);
        {
            let mut st = a.shared.state.lock().unwrap();
            let next = st.chain.as_ref().unwrap().seq();
            let mut seen = st.clock.first_seen().clone();
            seen.insert(next, a.shared.clock.now_ms() - 60 * 60 * 1000);
            st.clock.restore(seen);
        }
        a.shared.chain_version.send_modify(|v| *v += 1);
        let fresh = Attestation::create(&at_n, "d-1", a.d1.signing_key(), a.shared.clock.now_ms());
        assert!(a.shared.state.lock().unwrap().attest(fresh));
        // The paused clock moves on 2.5 s: past a lapse that was 1.5 s off.
        tokio::time::sleep(Duration::from_millis(2_500)).await;
        assert_eq!(*a.heard_closes.lock().unwrap(), vec![(4, CHANNEL_STALE)]);
        assert_eq!(served(&channel).await, None);
    }

    /// A stream that races a chain change taking away the
    /// word the channel stood on (its chain version not seen yet) is judged
    /// on the chain as it is, not on the lapse worked out before.
    #[tokio::test]
    async fn a_stream_racing_a_chain_change_is_judged_on_the_chain_as_it_is() {
        let mut a = account();
        attest(&a, "d-1", &a.d1, 0);
        let mut routes = Routes::new();
        let channel = connect(&a, &d2(), "d-2", 4, &mut routes).await.expect("fresh");
        assert_eq!(served(&channel).await, Some(200));
        take(
            &mut a,
            vec![Action::SetAdmin {
                id: "d-1".into(),
                admin: false,
            }],
        );
        assert_eq!(served(&channel).await, None, "not served");
        assert_eq!(*a.heard_closes.lock().unwrap(), vec![(4, CHANNEL_STALE)]);
    }

    /// A management request is held to the twelve hours when
    /// it is dispatched, not only when its stream opened — a device could
    /// hold back its `End` past them. On tokio's paused clock, so that its
    /// stream opens inside them however slow the machine.
    #[tokio::test(start_paused = true)]
    async fn a_management_request_is_judged_again_when_it_is_dispatched() {
        let a = clocked_account();
        attest(&a, "d-1", &a.d1, droppen_proto::chain::MANAGE_FRESHNESS_MS - 1_500);
        let mut routes = Routes::new();
        let channel = connect(&a, &d2(), "d-2", 4, &mut routes).await.expect("fresh");
        let held = rpc_held(&channel, "POST", "/rh/display-name", br#"{"name":"held"}"#, Duration::from_millis(2_500)).await;
        let (status, body) = held.expect("an answer");
        assert_eq!((status, body["error"].as_str(), body["reason"].as_str()), (412, Some("stale"), Some("stale")));
        assert_eq!(a.shared.state.lock().unwrap().display_name, None, "not renamed");
    }

    /// Routes of channels that ended here go — neither the
    /// hub nor a relay echoes this agent's `CLOSE`.
    #[test]
    fn routes_of_channels_that_ended_here_are_forgotten() {
        let (ended, rx) = mpsc::unbounded_channel();
        drop(rx);
        let (open, rx) = mpsc::unbounded_channel();
        std::mem::forget(rx);
        let mut routes: Routes = HashMap::from([(1, ("d-1".to_string(), [1; 32], ended)), (2, ("d-2".to_string(), [2; 32], open))]);
        drop_ended(&mut routes);
        assert_eq!(routes.keys().copied().collect::<Vec<_>>(), vec![2]);
    }

    // ---- a member that stops running AI ---------------------------------

    /// `SetHost false` for this machine: it stays in the account and keeps
    /// its state, closes every channel and accepts none, and its streams'
    /// writer loses the connection; the chain making it a host again (with
    /// its next machine key epoch) brings the writer back and lets devices in.
    #[tokio::test]
    async fn a_member_that_stops_running_ai_writes_no_streams_accepts_no_channels_and_resumes() {
        let (sync, mut events) = super::super::streams::Handle::captured();
        let mut a = account_with(sync);
        attest(&a, "d-2", &d2(), 0);
        let (frames, _frames_rx) = mpsc::unbounded_channel();
        let (text, _text_rx) = mpsc::unbounded_channel();
        // Whether the writer was given the connection, or had it taken back.
        let mut connection = move || {
            std::iter::from_fn(|| events.try_recv().ok())
                .filter_map(|e| match e {
                    super::super::streams::Event::Connected(..) => Some("connected"),
                    super::super::streams::Event::Disconnected => Some("disconnected"),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let mut writing = false;
        sync_streams(&a.shared, &mut writing, &frames, &text);
        assert!(writing);
        assert_eq!(connection(), vec!["connected"]);
        let mut routes = Routes::new();
        let _open = connect(&a, &a.d1, "d-1", 1, &mut routes).await.expect("a host lets an admin in");

        let stop = a
            .hub
            .draft(
                Signer::Device("d-1".into()),
                Action::SetHost {
                    id: "m-1".into(),
                    host: false,
                },
                3_000,
            )
            .sign(a.d1.signing_key());
        a.hub.apply(&stop, &mut ChainClock::history()).unwrap();
        let (out_tx, mut out_rx) = mpsc::unbounded_channel();
        let frame = Frame::Chain {
            ch: 0,
            entries: vec![stop.encode()],
        };
        on_frame(&a.shared, frame, &mut routes, &mut Pending::new(), &out_tx, &text);
        assert!(routes.is_empty() && closes(&mut out_rx) == vec![(1, 4403)], "every channel closes");
        {
            let st = a.shared.state.lock().unwrap();
            assert!(st.enrolled() && st.not_hosting() && !st.hosting() && !st.removed());
            assert_eq!(
                super::super::status::AgentStatus::of(&st).state,
                super::super::status::Standing::NotHosting
            );
        }
        assert!(!a.shared.cancel.is_cancelled(), "the link keeps running, to hear when it runs AI again");
        sync_streams(&a.shared, &mut writing, &frames, &text);
        assert!(!writing);
        assert_eq!(connection(), vec!["disconnected"]);
        attest(&a, "d-2", &d2(), 0);
        let refused = connect(&a, &a.d1, "d-1", 2, &mut routes).await.err().expect("no channel");
        assert_eq!(refused, vec![(2, 4401)]);
        let saved = AgentState::load(&a.shared.files).unwrap().expect("its state stays");
        assert!(saved.not_hosting());

        let key = [7u8; 32];
        let restart = vec![
            Action::SetHost {
                id: "m-1".into(),
                host: true,
            },
            Action::KeyEpochs(droppen_proto::chain::KeyCommits {
                user: None,
                machines: vec![(
                    "m-1".into(),
                    droppen_proto::chain::KeyCommit {
                        epoch: 0,
                        hash: droppen_proto::chain::machine_key_commit("a-1", "m-1", 0, &key),
                    },
                )],
            }),
        ];
        let entries: Vec<Entry> = restart
            .into_iter()
            .map(|action| {
                let e = a.hub.draft(Signer::Device("d-1".into()), action, 4_000).sign(a.d1.signing_key());
                a.hub.apply(&e, &mut ChainClock::history()).unwrap();
                e
            })
            .collect();
        let frame = Frame::Chain {
            ch: 0,
            entries: entries.iter().map(Entry::encode).collect(),
        };
        on_frame(&a.shared, frame, &mut routes, &mut Pending::new(), &out_tx, &text);
        assert!(a.shared.state.lock().unwrap().hosting(), "it runs AI again");
        sync_streams(&a.shared, &mut writing, &frames, &text);
        assert!(writing);
        assert_eq!(connection(), vec!["connected"]);
        attest(&a, "d-2", &d2(), 0);
        assert!(connect(&a, &a.d1, "d-1", 3, &mut routes).await.is_ok(), "and lets devices in again");
    }

    /// A hub batch that fails half-way is acted on, at the link, for
    /// everything it applied: the removed device's channel closed, both
    /// changes alerted, the state saved ([`assert_acted_on`]).
    #[tokio::test]
    async fn a_hub_batch_that_fails_half_way_is_acted_on_for_what_took_effect() {
        let mut a = account();
        let batch = half_bad_batch(&mut a);
        let (out_tx, mut out_rx) = mpsc::unbounded_channel();
        let (text_tx, _text_rx) = mpsc::unbounded_channel();
        let mut routes = routes_with_d2();
        let frame = Frame::Chain {
            ch: 0,
            entries: batch.iter().map(Entry::encode).collect(),
        };
        on_frame(&a.shared, frame, &mut routes, &mut Pending::new(), &out_tx, &text_tx);
        assert_acted_on(&a, &routes, &mut out_rx);
    }

    /// The same through a device's hello: its entries apply up to the
    /// spoiled one, the handshake is refused — and what applied is acted on.
    #[tokio::test]
    async fn a_hello_that_fails_half_way_is_acted_on_for_what_took_effect() {
        let mut a = account();
        let batch = half_bad_batch(&mut a);
        let machine_dh = a.shared.identity.dh_public();
        let binding = Binding {
            account: "a-1".into(),
            device: "d-1".into(),
            machine: "m-1".into(),
        };
        let mut initiator = droppen_proto::noise::Initiator::new(a.d1.dh(), &machine_dh, &binding).unwrap();
        let body = handshake::HelloBody {
            chain_seq: a.hub.seq(),
            chain_head: a.hub.head(),
            entries: batch,
            client: Vec::new(),
        };
        let hello = initiator.write_hello(now_ms_u64(), &body.encode().unwrap()).unwrap();
        let (out_tx, mut out_rx) = mpsc::unbounded_channel();
        let (text_tx, _text_rx) = mpsc::unbounded_channel();
        let mut routes = routes_with_d2();
        accept(&a.shared, 9, "d-1".into(), &hello, &mut routes, &out_tx, &text_tx);
        assert_acted_on(&a, &routes, &mut out_rx);
    }

    /// A self-activation with the recovery words — the moment a recovered
    /// device starts to count — is an alert like every other change to who is
    /// in the account, and nothing else is.
    #[test]
    fn every_change_to_who_is_in_the_account_is_an_alert() {
        let ak = MachineIdentity::from_seed(&[1; 32]);
        let dev = MachineIdentity::from_seed(&[2; 32]);
        let info = DeviceInfo {
            id: "d-1".into(),
            sign_key: dev.sign_public(),
            dh_key: dev.dh_public(),
            full: true,
        };
        let genesis = genesis_draft("a-1", ak.sign_public(), info, None, 1_000).sign(ak.signing_key());
        let state = ChainState::verify(std::slice::from_ref(&genesis), None, &mut ChainClock::history()).unwrap();
        let entry = |signer: Signer, action: Action| state.draft(signer, action, 2_000).sign(dev.signing_key());
        let said = |e: &Entry| account_change(e, None);
        assert_eq!(
            said(&entry(Signer::Recovery, Action::ActivateRecovered("d-r".into()))).as_deref(),
            Some("device d-r activated itself with the recovery words")
        );
        assert!(said(&entry(Signer::Device("d-1".into()), Action::ApproveDevice("d-r".into()))).is_some_and(|s| s.contains("approved by d-1")));
        assert!(said(&entry(Signer::Device("d-1".into()), Action::RemoveDevice("d-2".into()))).is_some());
        // Machines too: a machine added or removed is said everywhere.
        assert_eq!(
            said(&entry(Signer::Device("d-1".into()), Action::RemoveMachine("m-1".into()))).as_deref(),
            Some("device m-1 (runs AI) was removed by d-1")
        );
        let other = MachineIdentity::from_seed(&[5; 32]);
        assert_eq!(
            said(&entry(Signer::Device("d-1".into()), Action::AddMachine(other.info("m-2")))).as_deref(),
            Some("device m-2 (runs AI) was added by d-1")
        );
        // Key epochs on their own are said (N2); as part of a removal's rotation, the removal says it.
        let keys = entry(
            Signer::Device("d-1".into()),
            Action::KeyEpochs(droppen_proto::chain::KeyCommits {
                user: None,
                machines: vec![("m-1".into(), droppen_proto::chain::KeyCommit { epoch: 7, hash: [0; 32] })],
            }),
        );
        assert_eq!(
            account_change(&keys, None).as_deref(),
            Some("new keys were committed by d-1: 1 content key epoch(s)")
        );
        let removal = entry(Signer::Device("d-1".into()), Action::RemoveDevice("d-2".into()));
        assert!(account_change(&keys, Some(&removal)).is_none());
        let by_other = entry(Signer::Device("d-9".into()), Action::RemoveDevice("d-2".into()));
        assert!(
            account_change(&keys, Some(&by_other)).is_some(),
            "another signer's removal covers nothing of it"
        );
    }

    /// Every device added (with what it may do),
    /// every grant of admin, every host joining or restarting, every passkey
    /// slot and passkey join, every change to whom a host accepts control
    /// from is an alert this agent raises from its own chain — a hub cannot
    /// hold it back; the key epochs that come with a new host are covered by
    /// its addition.
    #[test]
    fn every_v3_change_to_who_is_in_the_account_or_who_controls_it_is_an_alert() {
        use droppen_proto::chain::{Accept, DeviceV3, Flags, KeyCommit, KeyCommits};
        let ak = MachineIdentity::from_seed(&[1; 32]);
        let dev = MachineIdentity::from_seed(&[2; 32]);
        let genesis = genesis_draft("a-1", ak.sign_public(), info("d-1", &dev), None, 1_000).sign(ak.signing_key());
        let mut state = ChainState::verify(std::slice::from_ref(&genesis), None, &mut ChainClock::history()).unwrap();
        // Any v3 entry makes what follows v3; drafts here are only described, not applied.
        let host = MachineIdentity::from_seed(&[6; 32]);
        let add_host = state
            .draft(
                Signer::Device("d-1".into()),
                Action::AddDevice3(DeviceV3 {
                    id: "h-2".into(),
                    sign_key: host.sign_public(),
                    dh_key: host.dh_public(),
                    flags: Flags { host: true, admin: false },
                }),
                2_000,
            )
            .sign(dev.signing_key());
        state.apply(&add_host, &mut ChainClock::history()).unwrap();
        let said = |e: &Entry| account_change(e, None);
        assert_eq!(said(&add_host).as_deref(), Some("device h-2 (runs AI) was added by d-1"));
        let entry = |action: Action| state.draft(Signer::Device("d-1".into()), action, 3_000).sign(dev.signing_key());
        let keys = entry(Action::KeyEpochs(KeyCommits {
            user: None,
            machines: vec![("h-2".into(), KeyCommit { epoch: 0, hash: [0; 32] })],
        }));
        assert!(
            account_change(&keys, Some(&add_host)).is_none(),
            "the new host's own key is part of its addition"
        );
        for (action, needle) in [
            (
                Action::SetAdmin {
                    id: "h-2".into(),
                    admin: true,
                },
                "h-2 can now manage the account",
            ),
            (
                Action::SetAdmin {
                    id: "h-2".into(),
                    admin: false,
                },
                "h-2 can no longer manage the account",
            ),
            (
                Action::SetHost {
                    id: "h-2".into(),
                    host: false,
                },
                "h-2 no longer runs AI",
            ),
            (
                Action::SetHost {
                    id: "h-2".into(),
                    host: true,
                },
                "h-2 runs AI again",
            ),
            (Action::RemoveDevice3("h-2".into()), "device h-2 was removed by d-1"),
            (Action::PasskeySlotRemove("p-1".into()), "passkey slot p-1 was removed"),
            (
                Action::SetAccept {
                    host: "m-1".into(),
                    from: Accept::Devices(vec!["h-2".into()]),
                },
                "m-1 now accepts control from admin devices and h-2",
            ),
            (
                Action::SetAccept {
                    host: "m-1".into(),
                    from: Accept::All,
                },
                "m-1 now accepts control from every device of the account",
            ),
        ] {
            let what = said(&entry(action)).unwrap_or_default();
            assert!(what.contains(needle), "{what:?} lacks {needle:?}");
        }
        let joined = state
            .draft(
                Signer::Passkey("p-1".into()),
                Action::AddDevice3(DeviceV3 {
                    id: "d-p".into(),
                    sign_key: host.sign_public(),
                    dh_key: host.dh_public(),
                    flags: Flags::NONE,
                }),
                4_000,
            )
            .sign(dev.signing_key());
        assert!(said(&joined).is_some_and(|s| s.contains("joining with passkey slot p-1") && s.contains("approve it")));
    }

    /// Host identity rotation (`docs/host-identity-rotation.md` §3.4 "告警"):
    /// a host renewing its identity key is a note with the new fingerprint as
    /// the device list shows it, said once — the machine key epoch that must
    /// follow is part of it — and this agent applies the entry like any other.
    #[test]
    fn a_host_renewing_its_identity_key_is_a_note_with_the_new_fingerprint() {
        use droppen_proto::chain::{Assurance, DeviceV3, Flags, HostRotation, KeyCommit, KeyCommits};
        let ak = MachineIdentity::from_seed(&[1; 32]);
        let dev = MachineIdentity::from_seed(&[2; 32]);
        let genesis = genesis_draft("a-1", ak.sign_public(), info("d-1", &dev), None, 1_000).sign(ak.signing_key());
        let mut state = ChainState::verify(std::slice::from_ref(&genesis), None, &mut ChainClock::history()).unwrap();
        let (old, new) = (MachineIdentity::from_seed(&[6; 32]), MachineIdentity::from_seed(&[7; 32]));
        let key = |epoch| {
            Action::KeyEpochs(KeyCommits {
                user: None,
                machines: vec![("h-2".into(), KeyCommit { epoch, hash: [epoch as u8; 32] })],
            })
        };
        let push = |state: &mut ChainState, action: Action| {
            let e = state.draft(Signer::Device("d-1".into()), action, 2_000 + state.seq()).sign(dev.signing_key());
            state.apply(&e, &mut ChainClock::history()).unwrap();
            e
        };
        let add = DeviceV3 {
            id: "h-2".into(),
            sign_key: old.sign_public(),
            dh_key: old.dh_public(),
            flags: Flags { host: true, admin: false },
        };
        push(&mut state, Action::AddDevice3(add));
        push(&mut state, key(0));
        let mut r = HostRotation {
            host: "h-2".into(),
            sign_key: new.sign_public(),
            dh_key: new.dh_public(),
            staged_seq: state.seq(),
            staged_head: state.head(),
            nonce: [1; 16],
            assurance: Assurance::Auto,
            old_sig: [0; 64],
            new_sig: [0; 64],
        };
        let body = r.body("a-1", &old.sign_public(), &old.dh_public());
        r.old_sig = droppen_proto::sig::sign(old.signing_key(), droppen_proto::sig::HOST_ROTATE, &body);
        r.new_sig = droppen_proto::sig::sign(new.signing_key(), droppen_proto::sig::HOST_ROTATE, &body);
        let rotate = push(&mut state, Action::RotateHostKey(r.clone()));
        let keys = push(&mut state, key(1));
        let fp = droppen_proto::identity::device_fingerprint_text(&new.sign_public(), &new.dh_public());
        assert_eq!(
            account_change(&rotate, None),
            Some(format!("device h-2 renewed its identity key (new fingerprint {fp}, written by d-1)"))
        );
        assert!(account_change(&keys, Some(&rotate)).is_none(), "its machine key is part of the renewal");
        let assured = state
            .draft(
                Signer::Device("d-1".into()),
                Action::RotateHostKey(HostRotation {
                    assurance: Assurance::OnDevice,
                    ..r
                }),
                9_000,
            )
            .sign(dev.signing_key());
        assert!(account_change(&assured, None).is_some_and(|s| s.contains("confirmed on the device")));
        // The account's renewal policy (kind 21) is a note too, each way.
        let policy = |on: bool| {
            state
                .draft(Signer::Device("d-1".into()), Action::SetRenewalPolicy { always_assured: on }, 9_001)
                .sign(dev.signing_key())
        };
        assert_eq!(
            account_change(&policy(true), None).as_deref(),
            Some("identity key renewals must now be confirmed on the device (set by d-1)")
        );
        assert_eq!(
            account_change(&policy(false), None).as_deref(),
            Some("identity key renewals may now be automatic (set by d-1)")
        );
        // A renewal pause (kind 22): its start names the control it pauses;
        // an end names the start's, from this agent's chain.
        let marker = |phase: droppen_proto::chain::PausePhase, removals: &[(&str, &[&str])]| {
            state
                .draft(
                    Signer::Device("d-1".into()),
                    Action::RenewalPause {
                        op: [7; 16],
                        phase,
                        removals: removals.iter().map(|(h, ids)| (h.to_string(), ids.iter().map(|i| i.to_string()).collect())).collect(),
                    },
                    9_002,
                )
                .sign(dev.signing_key())
        };
        use droppen_proto::chain::PausePhase::{Cancelled, Completed, Start};
        assert_eq!(
            account_change(&marker(Start, &[("h-2", &["m-1", "d-2"][..]), ("m-1", &["h-2"][..])]), None).as_deref(),
            Some("control by m-1, d-2 over h-2; h-2 over m-1 is paused while identity keys are renewed (by d-1)")
        );
        let started = vec![("h-2".to_string(), vec!["m-1".to_string()])];
        assert_eq!(
            account_change_in(&marker(Completed, &[]), None, Some(&started)).as_deref(),
            Some("control by m-1 over h-2 resumes (by d-1)")
        );
        assert_eq!(
            account_change_in(&marker(Cancelled, &[]), None, Some(&started)).as_deref(),
            Some("the pause of control by m-1 over h-2 was ended (by d-1)")
        );
        assert_eq!(
            account_change(&marker(Completed, &[]), None).as_deref(),
            Some("control by the paused devices resumes (by d-1)")
        );
        // From this agent's chain: "resumes" names only what comes back — not an
        // edge a hand SetAccept dropped from the base during the pause.
        let plain = |id: &str, seed: u8| {
            let k = MachineIdentity::from_seed(&[seed; 32]);
            Action::AddDevice3(DeviceV3 {
                id: id.into(),
                sign_key: k.sign_public(),
                dh_key: k.dh_public(),
                flags: Flags::NONE,
            })
        };
        let accept = |ids: &[&str]| Action::SetAccept {
            host: "h-2".into(),
            from: droppen_proto::chain::Accept::Devices(ids.iter().map(|i| i.to_string()).collect()),
        };
        let pause = |op: u8, phase: droppen_proto::chain::PausePhase, ids: &[&str]| Action::RenewalPause {
            op: [op; 16],
            phase,
            removals: if ids.is_empty() { vec![] } else { vec![("h-2".into(), ids.iter().map(|i| i.to_string()).collect())] },
        };
        push(&mut state, plain("d-2", 8));
        push(&mut state, plain("d-3", 9));
        push(&mut state, accept(&["d-2", "d-3"]));
        let start = push(&mut state, pause(1, Start, &["d-2", "d-3"]));
        assert_eq!(
            account_change_in(&start, None, pause_notice_edges(&state, &start).as_deref()).as_deref(),
            Some("control by d-2, d-3 over h-2 is paused while identity keys are renewed (by d-1)")
        );
        push(&mut state, accept(&["d-3"]));
        push(&mut state, key(2));
        let done = push(&mut state, pause(1, Completed, &[]));
        assert_eq!(
            account_change_in(&done, None, pause_notice_edges(&state, &done).as_deref()).as_deref(),
            Some("control by d-3 over h-2 resumes (by d-1)"),
            "d-2 left the base during the pause"
        );
        push(&mut state, pause(2, Start, &["d-3"]));
        push(&mut state, Action::RemoveDevice3("d-3".into()));
        let done = push(&mut state, pause(2, Completed, &[]));
        assert_eq!(
            account_change_in(&done, None, pause_notice_edges(&state, &done).as_deref()).as_deref(),
            Some("a renewal pause was completed; none of the control it paused comes back (by d-1)")
        );
        // The renewed host is h-2 with its new keys, here as everywhere.
        assert_eq!(state.machine("h-2").map(|d| d.info.sign_key), Some(new.sign_public()));
        assert_eq!(state.keys_at("h-2", rotate.seq() - 1).map(|k| k.sign_key), Some(old.sign_public()));
    }

    #[test]
    fn deferred_mail_is_bounded_without_dropping_any_silently() {
        let mail = |id: i64, epoch: u32| json!({"t": "mail", "id": id, "epoch": epoch});
        let mut deferred = Vec::new();
        for id in 0..MAX_DEFERRED as i64 {
            assert!(defer(&mut deferred, mail(id, 5)).is_none());
        }
        assert!(defer(&mut deferred, mail(3, 5)).is_none(), "the same mail again is held once");
        assert_eq!(deferred.len(), MAX_DEFERRED);
        let out = defer(&mut deferred, mail(1000, 5)).expect("the oldest is pushed out");
        assert_eq!(out["id"], 0);
        assert_eq!(deferred.len(), MAX_DEFERRED);
        // Pushed out: acknowledged when moot, else released to the mailbox — never dropped.
        assert_eq!(serde_json::to_value(evicted_message(&mail(0, 2), Some(3))).unwrap(), json!({"t": "mail_ack", "id": 0}));
        assert_eq!(serde_json::to_value(evicted_message(&mail(0, 5), Some(3))).unwrap(), json!({"t": "mail_release", "id": 0}));
        assert_eq!(serde_json::to_value(evicted_message(&mail(0, 5), None)).unwrap(), json!({"t": "mail_release", "id": 0}));
    }

    fn closes(out: &mut mpsc::UnboundedReceiver<Frame>) -> Vec<(u32, u16)> {
        let mut closed = Vec::new();
        while let Ok(frame) = out.try_recv() {
            if let Frame::Close { ch, code, .. } = frame {
                closed.push((ch, code));
            }
        }
        closed
    }

    /// A relay is not trusted, and every `OPEN` it sends waits until that
    /// channel's first message or `CLOSE`: unbounded, a relay could grow the
    /// agent's memory without bound. At most 256 wait per connection; the
    /// rest are refused.
    #[tokio::test]
    async fn channels_opening_are_bounded_per_connection() {
        let a = account();
        let (out_tx, mut out_rx) = mpsc::unbounded_channel();
        let (text_tx, _text_rx) = mpsc::unbounded_channel();
        let mut routes = Routes::new();
        let mut pending = Pending::new();
        for ch in 1..=300u32 {
            let open = Frame::Open { ch, peer: "d-1".into() };
            on_channel_frame(&a.shared, open, &mut routes, &mut pending, &out_tx, &text_tx);
        }
        assert_eq!(pending.len(), 256);
        assert_eq!(closes(&mut out_rx), (257..=300).map(|ch| (ch, 4409)).collect::<Vec<_>>());
        let again = Frame::Open { ch: 1, peer: "d-1".into() };
        on_channel_frame(&a.shared, again, &mut routes, &mut pending, &out_tx, &text_tx);
        assert!(closes(&mut out_rx).is_empty(), "an OPEN already waiting takes no more room");
    }

    /// An `OPEN` with no first message waits 30 s at most, then it is refused
    /// and its room is free again.
    #[tokio::test]
    async fn channels_opening_wait_thirty_seconds_at_most() {
        let a = account();
        let (out_tx, mut out_rx) = mpsc::unbounded_channel();
        let (text_tx, _text_rx) = mpsc::unbounded_channel();
        let mut routes = Routes::new();
        let mut pending = Pending::new();
        for ch in 1..=MAX_PENDING as u32 {
            let open = Frame::Open { ch, peer: "d-1".into() };
            on_channel_frame(&a.shared, open, &mut routes, &mut pending, &out_tx, &text_tx);
        }
        let long_ago = Instant::now() - PENDING_FOR - Duration::from_secs(1);
        for ch in 1..=10 {
            pending.get_mut(&ch).unwrap().1 = long_ago;
        }
        let open = Frame::Open {
            ch: 1000,
            peer: "d-1".into(),
        };
        on_channel_frame(&a.shared, open, &mut routes, &mut pending, &out_tx, &text_tx);
        let mut closed = closes(&mut out_rx);
        closed.sort();
        assert_eq!(closed, (1..=10).map(|ch| (ch, 4408)).collect::<Vec<_>>(), "refused, not left waiting");
        assert!(pending.contains_key(&1000), "and the new one has room");
        assert_eq!(pending.len(), MAX_PENDING - 10 + 1);
        // Also with no new OPEN: the connection's periodic check.
        expire_pending(&mut pending, &out_tx, Instant::now() + PENDING_FOR);
        assert!(pending.is_empty());
        assert_eq!(closes(&mut out_rx).len(), MAX_PENDING - 10 + 1);
    }

    /// A hub on loopback that answers every sign-in with `error removed` and
    /// a 4403 close: what a lying (or wrong) hub can say. Its port, and how
    /// many sign-ins it refused.
    async fn refusing_hub() -> (u16, Arc<std::sync::atomic::AtomicUsize>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let refused = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = refused.clone();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let count = count.clone();
                tokio::spawn(async move {
                    let Ok(mut ws) = tokio_tungstenite::accept_async(tcp).await else {
                        return;
                    };
                    let challenge = json!({"t": "challenge", "nonce": "00".repeat(32), "hub": "ws://127.0.0.1", "version": 1});
                    let _ = ws.send(Message::Text(challenge.to_string().into())).await;
                    let _ = ws.next().await;
                    count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let error = json!({"t": "error", "code": "removed", "message": "this device was removed from the account"});
                    let _ = ws.send(Message::Text(error.to_string().into())).await;
                    let _ = ws
                        .send(Message::Close(Some(tokio_tungstenite::tungstenite::protocol::CloseFrame {
                            code: 4403.into(),
                            reason: "this device was removed from the account".into(),
                        })))
                        .await;
                });
            }
        });
        (port, refused)
    }

    /// A sign-in the hub refuses as "removed" must not mark this machine
    /// removed — that would stop the link for good, say "removed" in the
    /// settings and offer to wipe the keys — on the hub's word alone. Only
    /// this machine's own verified chain removes it; a refusal is a failure
    /// like any other: said, and retried.
    #[tokio::test]
    async fn the_hub_saying_removed_is_not_a_removal() {
        let a = account();
        let (port, refused) = refusing_hub().await;
        a.shared.state.lock().unwrap().hub = format!("ws://127.0.0.1:{port}");
        let task = tokio::spawn(run(a.shared.clone()));
        let deadline = Instant::now() + Duration::from_secs(10);
        while refused.load(std::sync::atomic::Ordering::SeqCst) < 2 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(refused.load(std::sync::atomic::Ordering::SeqCst) >= 2, "it tries again");
        assert!(!a.shared.cancel.is_cancelled() && !task.is_finished(), "the link keeps running");
        assert!(!a.shared.state.lock().unwrap().removed(), "not removed on the hub's word");
        let saved = AgentState::load(&a.shared.files).unwrap();
        assert!(saved.is_none_or(|st| !st.removed()), "nor saved as removed");
        let health = a.shared.health.lock().unwrap().clone();
        assert!(health.refused.as_deref().is_some_and(|r| r.contains("removed")), "{health:?}");
        a.shared.cancel.cancel();
        let _ = task.await;
    }

    /// The same machine's own chain removing it does stop the link.
    #[tokio::test]
    async fn the_verified_chain_removing_this_machine_stops_the_link() {
        let mut a = account();
        // The other devices' keys it held as a device go with it.
        let mut keys = droppen_aggregator::keys::HostKeys::load(&a.shared.paths, "a-1", "m-1").unwrap();
        keys.put("m-2", 0, &[2; 32]).unwrap();
        assert!(droppen_aggregator::keys::path(&a.shared.paths).exists());
        let rm = a
            .hub
            .draft(Signer::Device("d-1".into()), Action::RemoveMachine("m-1".into()), 3_000)
            .sign(a.d1.signing_key());
        a.hub.apply(&rm, &mut ChainClock::history()).unwrap();
        let (out_tx, _out_rx) = mpsc::unbounded_channel();
        let (text_tx, _text_rx) = mpsc::unbounded_channel();
        let frame = Frame::Chain {
            ch: 0,
            entries: vec![rm.encode()],
        };
        on_frame(&a.shared, frame, &mut Routes::new(), &mut Pending::new(), &out_tx, &text_tx);
        assert!(a.shared.state.lock().unwrap().removed());
        assert!(a.shared.cancel.is_cancelled(), "the link stops");
        assert!(AgentState::load(&a.shared.files).unwrap().unwrap().removed(), "and stays stopped");
        assert!(!droppen_aggregator::dir(&a.shared.paths).exists(), "the other devices' keys are gone");
    }

    /// Stopping a link — also one that already ended on its own, which is
    /// what a restart does first — ends its device role, however stuck it is:
    /// a restart must not leave the retired role running.
    #[tokio::test]
    async fn stopping_a_link_that_ended_ends_its_device_role_too() {
        struct Dropped(Arc<std::sync::atomic::AtomicBool>);
        impl Drop for Dropped {
            fn drop(&mut self) {
                self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let a = account();
        let ended = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Dropped(ended.clone());
        let copies_ended = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let copies_flag = Dropped(copies_ended.clone());
        // A device role stuck for good: it never looks at the token.
        let control = tokio::spawn(async move {
            let _flag = flag;
            std::future::pending::<()>().await;
        });
        // And its copies task too.
        let copies = tokio::spawn(async move {
            let _flag = copies_flag;
            std::future::pending::<()>().await;
        });
        let running = Running {
            shared: a.shared.clone(),
            task: tokio::spawn(async {}),
            sync_task: tokio::spawn(async {}),
            control: Some(control),
            control_status: Arc::new(Mutex::new(droppen_aggregator::controller::Status::default())),
            copies: Some(copies),
            copies_status: Arc::default(),
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(running.finished(), "the link itself ended");
        tokio::time::timeout(Duration::from_secs(5), running.stop()).await.expect("stop returns");
        assert!(ended.load(std::sync::atomic::Ordering::SeqCst), "the stuck device role was ended");
        assert!(copies_ended.load(std::sync::atomic::Ordering::SeqCst), "the stuck copies task was ended");
    }

    /// A machine whose chain removed it — learnt by a build that kept
    /// `aggregator/`, or before a stop — must never start its link again, and
    /// loses the other devices' keys when it tries.
    #[tokio::test]
    async fn a_removed_machine_does_not_start_and_its_other_devices_keys_go() {
        let mut a = account();
        let rm = a
            .hub
            .draft(Signer::Device("d-1".into()), Action::RemoveMachine("m-1".into()), 3_000)
            .sign(a.d1.signing_key());
        a.hub.apply(&rm, &mut ChainClock::history()).unwrap();
        {
            let mut st = a.shared.state.lock().unwrap();
            assert!(st.absorb(&[rm], now_ms_u64()).error.is_none());
            assert!(st.removed());
        }
        a.shared.save();
        let mut keys = droppen_aggregator::keys::HostKeys::load(&a.shared.paths, "a-1", "m-1").unwrap();
        keys.put("m-2", 0, &[2; 32]).unwrap();
        let refused = startable(&a.shared.paths).err().expect("a removed machine does not start");
        assert!(refused.contains("removed"), "{refused}");
        assert!(!droppen_aggregator::dir(&a.shared.paths).exists(), "the other devices' keys are gone");
    }

    /// A host's mailbox is shared between its
    /// agent and its device role. The agent acknowledges only what it
    /// handles (purpose 2, its own machine key — taken, or refused for good);
    /// every other purpose is released, so the device role can still take it.
    #[tokio::test]
    async fn the_agent_acknowledges_only_its_own_mail_and_releases_the_rest() {
        let a = account();
        let (text_tx, mut text_rx) = mpsc::unbounded_channel();
        let said = |rx: &mut mpsc::UnboundedReceiver<String>| -> Vec<Value> {
            std::iter::from_fn(|| rx.try_recv().ok())
                .map(|t| serde_json::from_str(&t).unwrap())
                .collect()
        };
        for (id, purpose) in [(1, json!(5)), (2, json!(1)), (3, json!(4)), (4, Value::Null), (5, json!("2"))] {
            let mail = json!({"t": "mail", "id": id, "purpose": purpose, "sender": "d-1", "epoch": 0, "sealed": "00"});
            on_control(&a.shared, &mail, &text_tx);
            assert_eq!(said(&mut text_rx), vec![json!({"t": "mail_release", "id": id})], "purpose {purpose}");
        }
        // Its own purpose: a delivery it refuses for good is acknowledged.
        let junk = json!({"t": "mail", "id": 9, "purpose": 2, "sender": "d-1", "epoch": 0, "sealed": "zz"});
        on_control(&a.shared, &junk, &text_tx);
        assert_eq!(said(&mut text_rx), vec![json!({"t": "mail_ack", "id": 9})]);
        // Even with no chain yet, another purpose is released at once, not held.
        a.shared.state.lock().unwrap().chain = None;
        on_control(&a.shared, &json!({"t": "mail", "id": 10, "purpose": 5}), &text_tx);
        assert_eq!(said(&mut text_rx), vec![json!({"t": "mail_release", "id": 10})]);
        assert!(a.shared.deferred_mail.lock().unwrap().is_empty());
    }

    /// The alert for a new host covers only that host's own
    /// first machine key epoch, and a removal's alert the rotation after it.
    /// A user-key rotation after adding a plain device, a key epoch entry
    /// that also commits a user key or other hosts' keys, and key epochs
    /// after key epochs are each their own alert.
    #[test]
    fn only_a_new_hosts_own_key_or_a_removals_rotation_rides_on_its_alert() {
        use droppen_proto::chain::{DeviceV3, Flags, KeyCommit, KeyCommits};
        let ak = MachineIdentity::from_seed(&[1; 32]);
        let dev = MachineIdentity::from_seed(&[2; 32]);
        let genesis = genesis_draft("a-1", ak.sign_public(), info("d-1", &dev), None, 1_000).sign(ak.signing_key());
        let state = ChainState::verify(std::slice::from_ref(&genesis), None, &mut ChainClock::history()).unwrap();
        let by = |signer: &str, action: Action| state.draft(Signer::Device(signer.into()), action, 2_000).sign(dev.signing_key());
        let device = |id: &str, host: bool| {
            Action::AddDevice3(DeviceV3 {
                id: id.into(),
                sign_key: dev.sign_public(),
                dh_key: dev.dh_public(),
                flags: Flags { host, admin: false },
            })
        };
        let commit = KeyCommit { epoch: 0, hash: [0; 32] };
        let keys = |user: bool, hosts: &[&str]| {
            by(
                "d-1",
                Action::KeyEpochs(KeyCommits {
                    user: user.then_some(commit),
                    machines: hosts.iter().map(|h| (h.to_string(), commit)).collect(),
                }),
            )
        };
        let covered = |entry: &Entry, prev: &Entry| account_change(entry, Some(prev)).is_none();
        let add_host = by("d-1", device("h-2", true));
        let add_plain = by("d-1", device("d-3", false));
        let restart = by(
            "d-1",
            Action::SetHost {
                id: "h-2".into(),
                host: true,
            },
        );
        let add_machine = by("d-1", Action::AddMachine(dev.info("m-2")));
        let removal = by("d-1", Action::RemoveDevice3("d-9".into()));
        assert!(covered(&keys(false, &["h-2"]), &add_host), "the new host's own first key");
        assert!(covered(&keys(false, &["h-2"]), &restart), "a host running AI again: its new key");
        assert!(covered(&keys(false, &["m-2"]), &add_machine), "v2: a machine's own key");
        assert!(covered(&keys(true, &["h-2", "m-1"]), &removal), "a removal's rotation");
        assert!(!covered(&keys(true, &[]), &add_plain), "a user-key rotation after adding a plain device");
        assert!(!covered(&keys(false, &["m-1"]), &add_plain), "a plain device has no key of its own");
        assert!(!covered(&keys(true, &["h-2"]), &add_host), "a user key next to the new host's");
        assert!(
            !covered(&keys(false, &["h-2", "m-1"]), &add_host),
            "other hosts' keys next to the new host's"
        );
        assert!(!covered(&keys(false, &["m-1"]), &add_host), "another host's key after a new host");
        assert!(!covered(&keys(true, &[]), &keys(false, &["h-2"])), "key epochs after key epochs");
        let other_signer = state
            .draft(Signer::Device("d-2".into()), device("h-2", true), 2_000)
            .sign(dev.signing_key());
        assert!(
            !covered(&keys(false, &["h-2"]), &other_signer),
            "another signer's addition covers nothing"
        );
        let said = account_change(&keys(true, &[]), Some(&add_plain)).unwrap();
        assert_eq!(said, "new keys were committed by d-1: user key epoch 0");
    }

    /// Entries a direct hello teaches while the hub link is down are saved
    /// and acted on as any chain advance: every connection's route table is
    /// told to sweep, and the change is alerted — not only saved.
    #[tokio::test]
    async fn a_direct_hello_with_the_hub_link_down_still_sweeps_every_connection() {
        let mut a = account();
        assert!(a.shared.hub_text.lock().unwrap().is_none(), "the hub link is down");
        let mut sweeps = a.shared.chain_version.subscribe();
        let rm = a
            .hub
            .draft(Signer::Device("d-1".into()), Action::RemoveDevice("d-2".into()), 3_000)
            .sign(a.d1.signing_key());
        a.hub.apply(&rm, &mut ChainClock::history()).unwrap();
        let bind = DirectBinding {
            binding: Binding {
                account: "a-1".into(),
                device: "d-1".into(),
                machine: "m-1".into(),
            },
            relay_hash: [1; 32],
            nonce: [2; 32],
            device_fp: [3; 32],
            agent_fp: [4; 32],
        };
        let machine_dh = a.shared.identity.dh_public();
        let mut initiator = droppen_proto::noise::Initiator::with_prologue(a.d1.dh(), &machine_dh, &bind.prologue().unwrap()).unwrap();
        let body = handshake::HelloBody {
            chain_seq: a.hub.seq(),
            chain_head: a.hub.head(),
            entries: vec![rm],
            client: Vec::new(),
        };
        let hello = initiator.write_hello(now_ms_u64(), &body.encode().unwrap()).unwrap();
        let _ = LinkAdmit { shared: a.shared.clone() }.admit("d-1", &bind, &hello);
        assert!(a.shared.state.lock().unwrap().chain.as_ref().unwrap().device("d-2").is_none());
        assert!(sweeps.has_changed().unwrap(), "every relay connection is told to sweep");
        // What a relay connection does on that word: d-2's channel closes.
        let (out_tx, mut out_rx) = mpsc::unbounded_channel();
        sweeps.mark_unchanged();
        let mut routes = routes_with_d2();
        drop_removed(&a.shared, &mut routes, &out_tx);
        assert!(routes.is_empty());
        assert_eq!(closes(&mut out_rx), vec![(7, 4403)]);
        assert_eq!(
            a.shared.state.lock().unwrap().changes.iter().map(|a| a.what.clone()).collect::<Vec<_>>(),
            vec!["device d-2 was removed by d-1".to_string()]
        );
    }

    /// A hub on loopback that signs the agent in and then only carries
    /// frames: what the test hands it goes to the agent, and every frame the
    /// agent sends (heartbeats aside) comes back to the test.
    async fn carrying_hub() -> (u16, mpsc::UnboundedSender<Frame>, mpsc::UnboundedReceiver<Frame>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (to_agent, mut for_agent) = mpsc::unbounded_channel::<Frame>();
        let (from_agent, heard) = mpsc::unbounded_channel::<Frame>();
        tokio::spawn(async move {
            let Ok((tcp, _)) = listener.accept().await else { return };
            let Ok(ws) = tokio_tungstenite::accept_async(tcp).await else {
                return;
            };
            let (mut sink, mut source) = ws.split();
            let challenge = json!({"t": "challenge", "nonce": "00".repeat(32), "hub": "ws://127.0.0.1", "version": 1});
            if sink.send(Message::Text(challenge.to_string().into())).await.is_err() {
                return;
            }
            let _login = source.next().await;
            if sink.send(Message::Text(json!({"t": "welcome"}).to_string().into())).await.is_err() {
                return;
            }
            loop {
                tokio::select! {
                    frame = for_agent.recv() => {
                        let Some(frame) = frame else { break };
                        if sink.send(Message::Binary(frame.encode().unwrap().into())).await.is_err() {
                            break;
                        }
                    }
                    message = source.next() => match message {
                        Some(Ok(Message::Binary(bytes))) => match Frame::decode(&bytes) {
                            Ok(Frame::Ping { .. } | Frame::Pong { .. }) | Err(_) => {}
                            Ok(frame) => {
                                let _ = from_agent.send(frame);
                            }
                        },
                        Some(Ok(_)) => {}
                        _ => break,
                    },
                }
            }
        });
        (port, to_agent, heard)
    }

    /// `device`'s (keys `key`) first handshake message over the hub or a
    /// relay, at this agent's chain head, teaching `entries`.
    fn hello(a: &Account, key: &MachineIdentity, device: &str, entries: Vec<Entry>) -> Vec<u8> {
        hello_from(a, key, device, entries).1
    }

    /// [`hello`], with the device's end of the handshake, which reads the
    /// agent's reply.
    fn hello_from(a: &Account, key: &MachineIdentity, device: &str, entries: Vec<Entry>) -> (droppen_proto::noise::Initiator, Vec<u8>) {
        let binding = Binding {
            account: "a-1".into(),
            device: device.into(),
            machine: "m-1".into(),
        };
        let mut initiator = droppen_proto::noise::Initiator::new(key.dh(), &a.shared.identity.dh_public(), &binding).unwrap();
        let body = handshake::HelloBody {
            chain_seq: a.hub.seq(),
            chain_head: a.hub.head(),
            entries,
            client: Vec::new(),
        };
        let message = initiator.write_hello(now_ms_u64(), &body.encode().unwrap()).unwrap();
        (initiator, message)
    }

    /// The next frame the hub heard from the agent on one channel, within
    /// five seconds.
    async fn next_heard(frames: &mut mpsc::UnboundedReceiver<Frame>) -> Option<Frame> {
        tokio::time::timeout(Duration::from_secs(5), frames.recv()).await.ok().flatten()
    }

    /// The hub connection sweeps its own channels on every chain advance,
    /// wherever the entries were learnt. A removal that a device's hello on a
    /// relay, or a direct hello, teaches this agent — entries the hub
    /// connection never sees itself — still closes the removed device's
    /// channel on the hub path at once (4403), and only that channel: d-1's,
    /// open beside it, still serves.
    #[tokio::test]
    async fn a_removal_learnt_from_a_relay_or_direct_hello_closes_the_hub_paths_channels() {
        for via_relay in [true, false] {
            let via = if via_relay { "a relay hello" } else { "a direct hello" };
            let mut a = account();
            // Each of the two admins vouches for this view, so each one's
            // channel opens on the other's word.
            attest(&a, "d-1", &a.d1, 0);
            attest(&a, "d-2", &d2(), 0);
            let (port, hub, mut heard) = carrying_hub().await;
            a.shared.state.lock().unwrap().hub = format!("ws://127.0.0.1:{port}");
            let link = tokio::spawn(run(a.shared.clone()));

            // What the hub hears, by channel, so that nothing of d-1's is
            // lost while the test waits on d-2's.
            let (to_d1, mut on_d1) = mpsc::unbounded_channel::<Frame>();
            let (to_d2, mut on_d2) = mpsc::unbounded_channel::<Frame>();
            tokio::spawn(async move {
                while let Some(frame) = heard.recv().await {
                    let ch = match &frame {
                        Frame::Data { ch, .. } | Frame::Close { ch, .. } | Frame::Credit { ch, .. } => *ch,
                        _ => continue,
                    };
                    let _ = match ch {
                        6 => to_d1.send(frame),
                        7 => to_d2.send(frame),
                        _ => Ok(()),
                    };
                }
            });

            // d-1 on channel 6 and d-2 on channel 7, carried by the hub, each
            // opened: the agent's reply says so, rather than refusing.
            let mut d1_transport = None;
            for (ch, device, key, frames) in [(6, "d-1", &a.d1, &mut on_d1), (7, "d-2", &d2(), &mut on_d2)] {
                hub.send(Frame::Open { ch, peer: device.into() }).unwrap();
                let (initiator, first) = hello_from(&a, key, device, Vec::new());
                hub.send(Frame::Data { ch, payload: first }).unwrap();
                let reply = match next_heard(frames).await {
                    Some(Frame::Data { payload, .. }) => payload,
                    other => panic!("{via}: channel {ch} was not answered: {other:?}"),
                };
                let (transport, body) = initiator.read_reply(&reply, RekeyPolicy::default(), now_ms_u64()).unwrap();
                let status = handshake::ReplyBody::decode(&body).unwrap().status;
                assert_eq!(status, handshake::ReplyStatus::Accepted, "{via}: channel {ch} opened");
                if ch == 6 {
                    d1_transport = Some(transport);
                }
            }

            // d-1 removes d-2; this agent learns it off the hub connection.
            let rm = a
                .hub
                .draft(Signer::Device("d-1".into()), Action::RemoveDevice("d-2".into()), 3_000)
                .sign(a.d1.signing_key());
            a.hub.apply(&rm, &mut ChainClock::history()).unwrap();
            if via_relay {
                // What a relay connection does with a device's first message.
                let (relay_out, _relay_frames) = mpsc::unbounded_channel();
                let (relay_text, _relay_said) = mpsc::unbounded_channel();
                let mut relay_routes = Routes::new();
                let taught = hello(&a, &a.d1, "d-1", vec![rm]);
                accept(&a.shared, 100, "d-1".into(), &taught, &mut relay_routes, &relay_out, &relay_text);
            } else {
                let bind = DirectBinding {
                    binding: Binding {
                        account: "a-1".into(),
                        device: "d-1".into(),
                        machine: "m-1".into(),
                    },
                    relay_hash: [1; 32],
                    nonce: [2; 32],
                    device_fp: [3; 32],
                    agent_fp: [4; 32],
                };
                let machine_dh = a.shared.identity.dh_public();
                let mut initiator = droppen_proto::noise::Initiator::with_prologue(a.d1.dh(), &machine_dh, &bind.prologue().unwrap()).unwrap();
                let body = handshake::HelloBody {
                    chain_seq: a.hub.seq(),
                    chain_head: a.hub.head(),
                    entries: vec![rm],
                    client: Vec::new(),
                };
                let taught = initiator.write_hello(now_ms_u64(), &body.encode().unwrap()).unwrap();
                let _ = LinkAdmit { shared: a.shared.clone() }.admit("d-1", &bind, &taught);
            }
            assert!(
                a.shared.state.lock().unwrap().chain.as_ref().unwrap().device("d-2").is_none(),
                "{via}: the removal took effect"
            );

            match next_heard(&mut on_d2).await {
                Some(Frame::Close { ch: 7, code: 4403, .. }) => {}
                other => panic!("{via}: d-2's channel on the hub path was not closed: {other:?}"),
            }

            // d-1's channel is still open: a request on it is served.
            let session = Session::new(6, d1_transport.take().expect("d-1's channel"), Role::Initiator);
            let (d1_out, mut d1_frames) = mpsc::unbounded_channel();
            let (d1_channel, _incoming) = Channel::spawn(session, on_d1, d1_out);
            let to_hub = hub.clone();
            tokio::spawn(async move {
                while let Some(frame) = d1_frames.recv().await {
                    if to_hub.send(frame).is_err() {
                        break;
                    }
                }
            });
            assert_eq!(served(&d1_channel).await, Some(200), "{via}: d-1's channel stays open");
            a.shared.cancel.cancel();
            let _ = link.await;
        }
    }

    #[test]
    fn conflicts_are_told_apart_from_refused_entries() {
        assert!(ChainError::Fork { seq: 3 }.is_conflict());
        assert!(ChainError::GenesisMismatch.is_conflict());
        assert!(!ChainError::TooEarly { seq: 3, ready_ms: 1 }.is_conflict());
        assert!(!ChainError::BadSignature { seq: 3 }.is_conflict());
    }

    #[test]
    fn a_stale_link_stops_without_overwriting_a_newer_enrollment_on_disk() {
        let mut a = account();
        let files = a.shared.files.clone();
        // Save m-1's state, then replace state.json on disk with a newer enrollment (m-2).
        a.shared.save();
        let newer = AgentState::enrolling("wss://hub.example", "a-1", "m-2", [9; 16], 9_999);
        let newer_nonce = newer.enroll_nonce().unwrap().to_string();
        files.forget_enrollment().unwrap();
        newer.save(&files).unwrap();

        // Advance the chain on the stale m-1 link: it must refuse to overwrite
        // state.json and cancel itself.
        let rm = a
            .hub
            .draft(Signer::Device("d-1".into()), Action::RemoveDevice("d-2".into()), 3_000)
            .sign(a.d1.signing_key());
        a.hub.apply(&rm, &mut ChainClock::history()).unwrap();
        let (out_tx, _out_rx) = mpsc::unbounded_channel();
        let (text_tx, _text_rx) = mpsc::unbounded_channel();
        let frame = Frame::Chain {
            ch: 0,
            entries: vec![rm.encode()],
        };
        on_frame(&a.shared, frame, &mut Routes::new(), &mut Pending::new(), &out_tx, &text_tx);

        assert!(a.shared.cancel.is_cancelled(), "stale link cancels itself on conflict");
        let on_disk = AgentState::load(&files).unwrap().unwrap();
        assert_eq!(on_disk.machine, "m-2", "newer enrollment on disk must stay intact");
        assert_eq!(on_disk.enroll_nonce(), Some(newer_nonce.as_str()));
    }

    #[test]
    fn account_change_formats_known_device_names_with_id_and_falls_back_cleanly() {
        use super::alerts::{account_change_with_names, format_device};
        use droppen_proto::chain::{Accept, DeviceV3, Flags, PausePhase};
        let ak = MachineIdentity::from_seed(&[1; 32]);
        let dev = MachineIdentity::from_seed(&[2; 32]);
        let host = MachineIdentity::from_seed(&[6; 32]);
        let genesis = genesis_draft("a-1", ak.sign_public(), info("d-1", &dev), None, 1_000).sign(ak.signing_key());
        let mut state = ChainState::verify(std::slice::from_ref(&genesis), None, &mut ChainClock::history()).unwrap();
        let entry = |state: &ChainState, signer: Signer, action: Action| state.draft(signer, action, 2_000).sign(dev.signing_key());

        let mut names = std::collections::BTreeMap::new();
        names.insert("d-1".into(), "Mac · Chrome".into());
        names.insert("m-2".into(), "Studio Mac".into());
        names.insert("d-same".into(), "d-same".into());
        names.insert("d-blank".into(), "   ".into());
        names.insert("d-pending".into(), "iPhone · Safari".into());

        // Formatter rules: named, unnamed, same-as-id, blank.
        assert_eq!(format_device("d-1", &names), "Mac · Chrome (d-1)");
        assert_eq!(format_device("d-unknown", &names), "d-unknown");
        assert_eq!(format_device("d-same", &names), "d-same");
        assert_eq!(format_device("d-blank", &names), "d-blank");

        // Named add, remove, setHost, setAccept, renewalPause.
        let add_host = entry(
            &state,
            Signer::Device("d-1".into()),
            Action::AddDevice3(DeviceV3 {
                id: "m-2".into(),
                sign_key: host.sign_public(),
                dh_key: host.dh_public(),
                flags: Flags { host: true, admin: false },
            }),
        );
        state.apply(&add_host, &mut ChainClock::history()).unwrap();
        assert_eq!(
            account_change_with_names(&add_host, None, None, &names).as_deref(),
            Some("device Studio Mac (m-2) (runs AI) was added by Mac · Chrome (d-1)")
        );
        // Unnamed subject still names the signer and keeps the full subject id.
        let add_unnamed = entry(
            &state,
            Signer::Device("d-1".into()),
            Action::AddDevice3(DeviceV3 {
                id: "m-unseen".into(),
                sign_key: host.sign_public(),
                dh_key: host.dh_public(),
                flags: Flags { host: true, admin: false },
            }),
        );
        assert_eq!(
            account_change_with_names(&add_unnamed, None, None, &names).as_deref(),
            Some("device m-unseen (runs AI) was added by Mac · Chrome (d-1)")
        );
        let rm = entry(&state, Signer::Device("d-1".into()), Action::RemoveDevice3("m-2".into()));
        assert_eq!(
            account_change_with_names(&rm, None, None, &names).as_deref(),
            Some("device Studio Mac (m-2) was removed by Mac · Chrome (d-1)")
        );
        let accept = entry(
            &state,
            Signer::Device("d-1".into()),
            Action::SetAccept {
                host: "m-2".into(),
                from: Accept::Devices(vec!["d-unknown".into(), "d-1".into()]),
            },
        );
        assert_eq!(
            account_change_with_names(&accept, None, None, &names).as_deref(),
            Some("Studio Mac (m-2) now accepts control from admin devices and d-unknown, Mac · Chrome (d-1) (set by Mac · Chrome (d-1))")
        );
        let pause = entry(
            &state,
            Signer::Device("d-1".into()),
            Action::RenewalPause {
                op: [3; 16],
                phase: PausePhase::Start,
                removals: vec![("m-2".into(), vec!["d-1".into(), "d-unknown".into()])],
            },
        );
        assert_eq!(
            account_change_with_names(&pause, None, None, &names).as_deref(),
            Some("control by Mac · Chrome (d-1), d-unknown over Studio Mac (m-2) is paused while identity keys are renewed (by Mac · Chrome (d-1))")
        );

        // Anti-spoofing: pending passkey/recovery joins NEVER show a name even if present in names.
        let pk_join = entry(
            &state,
            Signer::Passkey("p-1".into()),
            Action::AddDevice3(DeviceV3 {
                id: "d-pending".into(),
                sign_key: host.sign_public(),
                dh_key: host.dh_public(),
                flags: Flags::NONE,
            }),
        );
        let pk_text = account_change_with_names(&pk_join, None, None, &names).unwrap();
        assert!(pk_text.contains("device d-pending is joining with passkey slot p-1"), "{pk_text}");
        assert!(!pk_text.contains("iPhone"), "{pk_text}");

        let rec_join = entry(
            &state,
            Signer::Recovery,
            Action::RecoveryJoin3(DeviceV3 {
                id: "d-pending".into(),
                sign_key: host.sign_public(),
                dh_key: host.dh_public(),
                flags: Flags { host: false, admin: true },
            }),
        );
        let rec_text = account_change_with_names(&rec_join, None, None, &names).unwrap();
        assert!(rec_text.contains("device d-pending (can manage the account) is coming back"), "{rec_text}");
        assert!(!rec_text.contains("iPhone"), "{rec_text}");
    }

    #[test]
    fn alert_account_changes_pushes_named_devices_and_excludes_pending_from_lookup() {
        use super::alerts::{alert_account_changes, collect_device_names};
        struct Capture(Arc<Mutex<Vec<(String, String)>>>);
        impl LinkHost for Capture {
            fn renew_push_keys<'a>(&'a self, _paths: &'a Paths) -> futures_util::future::BoxFuture<'a, std::io::Result<usize>> {
                Box::pin(async { Ok(0) })
            }
            fn account_change(&self, _paths: Arc<Paths>, title: String, body: String) {
                self.0.lock().unwrap().push((title, body));
            }
        }
        let pushed = Arc::new(Mutex::new(Vec::new()));
        let mut a = hosted_account(Arc::new(Capture(pushed.clone())));
        a.shared.state.lock().unwrap().display_name = Some("Studio Mac".into());
        {
            let mut names = a.shared.device_names.lock().unwrap();
            names.insert("d-1".into(), "Mac · Chrome".into());
            names.insert("d-2".into(), "iPhone · Safari".into());
            names.insert("d-thief".into(), "iPad · Safari".into());
        }
        let thief = MachineIdentity::from_seed(&[19; 32]);
        let rm = a
            .hub
            .draft(Signer::Device("d-1".into()), Action::RemoveDevice("d-2".into()), 3_000)
            .sign(a.d1.signing_key());
        a.hub.apply(&rm, &mut ChainClock::history()).unwrap();
        let join = a
            .hub
            .draft(Signer::Recovery, Action::RecoveryJoin(info("d-thief", &thief)), 3_001)
            .sign(&a.rk.signing);
        a.hub.apply(&join, &mut ChainClock::history()).unwrap();
        let accept = a
            .hub
            .draft(
                Signer::Device("d-1".into()),
                Action::SetAccept {
                    host: "m-1".into(),
                    from: droppen_proto::chain::Accept::Admins,
                },
                3_002,
            )
            .sign(a.d1.signing_key());
        let absorbed = a.shared.state.lock().unwrap().absorb(&[rm.clone(), join.clone()], 3_005);
        assert!(absorbed.error.is_none());

        // Pending device d-thief must be stripped from collect_device_names too.
        let names = collect_device_names(&a.shared);
        assert_eq!(names.get("m-1").map(String::as_str), Some("Studio Mac"));
        assert_eq!(names.get("d-1").map(String::as_str), Some("Mac · Chrome"));
        assert_eq!(names.get("d-2").map(String::as_str), Some("iPhone · Safari"), "removed device keeps its name");
        assert!(!names.contains_key("d-thief"), "pending recovery device never keeps a name");

        alert_account_changes(&a.shared, &[rm, join, accept]);
        let bodies: Vec<String> = pushed.lock().unwrap().iter().map(|(_, b)| b.clone()).collect();
        assert_eq!(
            bodies,
            vec![
                "device iPhone · Safari (d-2) was removed by Mac · Chrome (d-1)",
                "device d-thief is coming back with the recovery words",
                "Studio Mac (m-1) now accepts control from admin devices only (set by Mac · Chrome (d-1))",
            ]
        );
        let stored: Vec<String> = a.shared.state.lock().unwrap().changes.iter().map(|c| c.what.clone()).collect();
        assert_eq!(stored, bodies, "CLI status / state.json records the exact same formatted wording");
    }

    #[test]
    fn h2_self_activated_and_unapproved_recovery_or_passkey_devices_never_get_names() {
        use std::collections::BTreeMap;

        use super::alerts::{account_change_with_names, alert_account_changes, collect_device_names};
        use droppen_aggregator::controller::device_may_be_named;
        use droppen_proto::chain::{passkey_proof_body, DeviceV3, Flags, PasskeySlot, RECOVERY_DELAY_MS};
        use droppen_proto::sig;

        struct Capture(Arc<Mutex<Vec<(String, String)>>>);
        impl LinkHost for Capture {
            fn renew_push_keys<'a>(&'a self, _paths: &'a Paths) -> futures_util::future::BoxFuture<'a, std::io::Result<usize>> {
                Box::pin(async { Ok(0) })
            }
            fn account_change(&self, _paths: Arc<Paths>, title: String, body: String) {
                self.0.lock().unwrap().push((title, body));
            }
        }

        let pushed = Arc::new(Mutex::new(Vec::new()));
        let mut a = hosted_account(Arc::new(Capture(pushed.clone())));
        let slot_key = MachineIdentity::from_seed(&[21; 32]);
        let pk_self = MachineIdentity::from_seed(&[22; 32]);
        let rec_self = MachineIdentity::from_seed(&[23; 32]);
        let rec_ok = MachineIdentity::from_seed(&[24; 32]);

        // Seed spoofed UA labels in device_names cache to prove chain trust filters them out at every stage.
        {
            let mut names = a.shared.device_names.lock().unwrap();
            names.insert("d-1".into(), "Mac · Chrome".into());
            names.insert("d-pk-self".into(), "Windows · Edge".into());
            names.insert("d-rec-self".into(), "Linux · Firefox".into());
            names.insert("d-rec-ok".into(), "iPad · Safari".into());
            names.insert("d-offchain".into(), "iPhone · Safari".into());
        }

        // Add a v3 passkey slot, then run:
        // 1) passkey join -> self-activate -> remove (unapproved)
        // 2) recovery join -> self-activate -> remove (unapproved)
        // 3) recovery join -> admin approve -> remove (approved)
        let mut t = 10_000u64;
        let mut entries = Vec::new();
        let cred_hash = [7; 32];
        let salt_nonce = [8; 32];
        let proof_body = passkey_proof_body(a.hub.account(), &a.hub.account_key(), &slot_key.sign_public(), "p-1", &cred_hash, &salt_nonce);
        let proof = sig::sign(slot_key.signing_key(), sig::PASSKEY_PROOF, &proof_body);
        let slot = a
            .hub
            .draft(
                Signer::Device("d-1".into()),
                Action::PasskeySlotSet(PasskeySlot {
                    slot: "p-1".into(),
                    key: slot_key.sign_public(),
                    proof,
                    cred_hash,
                    salt_nonce,
                    grants: 0,
                    self_activate: true,
                }),
                t,
            )
            .sign(a.d1.signing_key());
        a.hub.apply(&slot, &mut ChainClock::history()).unwrap();
        entries.push(slot);
        t += 1;

        let pk_join = a
            .hub
            .draft(
                Signer::Passkey("p-1".into()),
                Action::AddDevice3(DeviceV3 {
                    id: "d-pk-self".into(),
                    sign_key: pk_self.sign_public(),
                    dh_key: pk_self.dh_public(),
                    flags: Flags::NONE,
                }),
                t,
            )
            .sign(slot_key.signing_key());
        a.hub.apply(&pk_join, &mut ChainClock::history()).unwrap();
        entries.push(pk_join.clone());

        let rec_join = a
            .hub
            .draft(
                Signer::Recovery,
                Action::RecoveryJoin3(DeviceV3 {
                    id: "d-rec-self".into(),
                    sign_key: rec_self.sign_public(),
                    dh_key: rec_self.dh_public(),
                    flags: Flags { host: false, admin: true },
                }),
                t + 1,
            )
            .sign(&a.rk.signing);
        a.hub.apply(&rec_join, &mut ChainClock::history()).unwrap();
        entries.push(rec_join.clone());

        let rec_ok_join = a
            .hub
            .draft(
                Signer::Recovery,
                Action::RecoveryJoin3(DeviceV3 {
                    id: "d-rec-ok".into(),
                    sign_key: rec_ok.sign_public(),
                    dh_key: rec_ok.dh_public(),
                    flags: Flags { host: false, admin: true },
                }),
                t + 2,
            )
            .sign(&a.rk.signing);
        a.hub.apply(&rec_ok_join, &mut ChainClock::history()).unwrap();
        entries.push(rec_ok_join.clone());

        t += RECOVERY_DELAY_MS + 10_000;
        let pk_act = a
            .hub
            .draft(Signer::Passkey("p-1".into()), Action::PasskeyActivate("d-pk-self".into()), t)
            .sign(slot_key.signing_key());
        a.hub.apply(&pk_act, &mut ChainClock::history()).unwrap();
        entries.push(pk_act.clone());

        let rec_act = a
            .hub
            .draft(Signer::Recovery, Action::ActivateRecovered("d-rec-self".into()), t + 1)
            .sign(&a.rk.signing);
        a.hub.apply(&rec_act, &mut ChainClock::history()).unwrap();
        entries.push(rec_act.clone());

        let rec_approve = a
            .hub
            .draft(Signer::Device("d-1".into()), Action::ApproveDevice("d-rec-ok".into()), t + 2)
            .sign(a.d1.signing_key());
        a.hub.apply(&rec_approve, &mut ChainClock::history()).unwrap();
        entries.push(rec_approve.clone());

        let rm_pk = a
            .hub
            .draft(Signer::Device("d-1".into()), Action::RemoveDevice3("d-pk-self".into()), t + 3)
            .sign(a.d1.signing_key());
        a.hub.apply(&rm_pk, &mut ChainClock::history()).unwrap();
        entries.push(rm_pk.clone());

        let rm_rec = a
            .hub
            .draft(Signer::Device("d-1".into()), Action::RemoveDevice3("d-rec-self".into()), t + 4)
            .sign(a.d1.signing_key());
        a.hub.apply(&rm_rec, &mut ChainClock::history()).unwrap();
        entries.push(rm_rec.clone());

        let rm_ok = a
            .hub
            .draft(Signer::Device("d-1".into()), Action::RemoveDevice3("d-rec-ok".into()), t + 5)
            .sign(a.d1.signing_key());
        a.hub.apply(&rm_ok, &mut ChainClock::history()).unwrap();
        entries.push(rm_ok.clone());

        // Absorb the joins first at t_join so the agent's clock records their first sighting as pending.
        let t_join = 10_010u64;
        let joins = &entries[..4];
        let absorbed_joins = a.shared.state.lock().unwrap().absorb(joins, t_join);
        assert!(absorbed_joins.error.is_none(), "{:?}", absorbed_joins.error);
        {
            let st = a.shared.state.lock().unwrap();
            let chain = st.chain.as_ref().unwrap();
            assert!(!device_may_be_named(chain, "d-pk-self"), "pending passkey device never named");
            assert!(!device_may_be_named(chain, "d-rec-self"), "pending recovery device never named");
            assert!(!device_may_be_named(chain, "d-rec-ok"), "pending recovery device never named");
        }
        // Then absorb the post-delay self-activations, admin approval, and removals once the delay has elapsed.
        let rest = &entries[4..];
        let absorbed = a.shared.state.lock().unwrap().absorb(rest, t_join + RECOVERY_DELAY_MS + 60_000);
        assert!(absorbed.error.is_none(), "{:?}", absorbed.error);

        {
            let st = a.shared.state.lock().unwrap();
            let chain = st.chain.as_ref().unwrap();
            assert!(!device_may_be_named(chain, "d-offchain"), "off-chain device never named");
            assert!(!device_may_be_named(chain, "d-pk-self"), "self-activated passkey device never named");
            assert!(!device_may_be_named(chain, "d-rec-self"), "self-activated recovery device never named");
            assert!(device_may_be_named(chain, "d-rec-ok"), "admin-approved recovery device may be named");
        }

        let names = collect_device_names(&a.shared);
        assert!(!names.contains_key("d-offchain"));
        assert!(!names.contains_key("d-pk-self"));
        assert!(!names.contains_key("d-rec-self"));
        assert_eq!(names.get("d-rec-ok").map(String::as_str), Some("iPad · Safari"));

        alert_account_changes(&a.shared, &[pk_act.clone(), rec_act.clone(), rm_pk, rm_rec, rm_ok]);
        let bodies: Vec<String> = pushed.lock().unwrap().iter().map(|(_, b)| b.clone()).collect();
        assert_eq!(
            bodies,
            vec![
                "device d-pk-self activated itself with its passkey",
                "device d-rec-self activated itself with the recovery words",
                "device d-pk-self was removed by Mac · Chrome (d-1)",
                "device d-rec-self was removed by Mac · Chrome (d-1)",
                "device iPad · Safari (d-rec-ok) was removed by Mac · Chrome (d-1)",
            ]
        );
        // Even with a pre-filled map, PasskeyActivate & ActivateRecovered hardcode bare ids.
        let mut forced = BTreeMap::new();
        forced.insert("d-pk-self".into(), "Windows · Edge".into());
        forced.insert("d-rec-self".into(), "Linux · Firefox".into());
        assert_eq!(
            account_change_with_names(&pk_act, None, None, &forced).as_deref(),
            Some("device d-pk-self activated itself with its passkey")
        );
        assert_eq!(
            account_change_with_names(&rec_act, None, None, &forced).as_deref(),
            Some("device d-rec-self activated itself with the recovery words")
        );
    }

    #[test]
    fn l1_l2_l6_sanitizes_control_bidi_chars_respects_300_char_budget_and_keeps_this_device_on_removal() {
        use std::collections::BTreeMap;

        use super::alerts::{account_change_with_names, format_device, sanitize_device_name};
        use super::lapse::on_removed;
        use droppen_proto::chain::Accept;

        // L1: strip control chars (\n, ESC) and bidi overrides (U+202E, U+2066), cap at 64 chars.
        assert_eq!(sanitize_device_name("  Lab\n\r\t\x1b[31m\u{202E}Mac\u{2066}  ").as_deref(), Some("Lab[31mMac"));
        assert_eq!(sanitize_device_name("\x07\u{202E}   "), None);
        assert_eq!(sanitize_device_name(&"a".repeat(80)).unwrap().chars().count(), 64);
        let dirty = BTreeMap::from([("m-1".to_string(), "Lab\n\x1b[31m\u{202E}Mac".to_string())]);
        assert_eq!(format_device("m-1", &dirty), "Lab[31mMac (m-1)");

        // L2: if names push a multi-device notice over MAX_ALARM_TEXT (300), fall back to bare ids so
        // pushed and stored texts stay identical without truncating `(set by …)`.
        struct Capture(Arc<Mutex<Vec<(String, String)>>>);
        impl LinkHost for Capture {
            fn renew_push_keys<'a>(&'a self, _paths: &'a Paths) -> futures_util::future::BoxFuture<'a, std::io::Result<usize>> {
                Box::pin(async { Ok(0) })
            }
            fn account_change(&self, _paths: Arc<Paths>, title: String, body: String) {
                self.0.lock().unwrap().push((title, body));
            }
        }
        let pushed = Arc::new(Mutex::new(Vec::new()));
        let a = hosted_account(Arc::new(Capture(pushed.clone())));
        let long_name = "W".repeat(60);
        let mut names = BTreeMap::new();
        names.insert("d-1".into(), long_name.clone());
        names.insert("m-1".into(), long_name.clone());
        let mut ids = Vec::new();
        for i in 2..=6 {
            let id = format!("d-{i}");
            names.insert(id.clone(), long_name.clone());
            ids.push(id);
        }
        let accept = a
            .hub
            .draft(
                Signer::Device("d-1".into()),
                Action::SetAccept {
                    host: "m-1".into(),
                    from: Accept::Devices(ids),
                },
                5_000,
            )
            .sign(a.d1.signing_key());
        let text = account_change_with_names(&accept, None, None, &names).unwrap();
        assert!(text.chars().count() <= super::state::MAX_ALARM_TEXT, "{text}");
        assert_eq!(
            text,
            "m-1 now accepts control from admin devices and d-2, d-3, d-4, d-5, d-6 (set by d-1)"
        );

        // L6: self-removal notification keeps "this device" phrasing alongside `Name (id)`.
        a.shared.state.lock().unwrap().display_name = Some("Studio Mac".into());
        on_removed(&a.shared, "removed by admin");
        let (_, body) = pushed.lock().unwrap().last().cloned().expect("removal push");
        assert_eq!(
            body,
            "this device, Studio Mac (m-1), was removed from the account (removed by admin); it no longer connects to Droppen"
        );
    }

    #[test]
    fn n2_transitive_trust_blocks_devices_approved_or_added_by_self_activated_admin() {
        use super::alerts::{alert_account_changes, collect_device_names};
        use droppen_aggregator::controller::device_may_be_named;
        use droppen_proto::chain::{passkey_proof_body, DeviceV3, Flags, PasskeySlot, RECOVERY_DELAY_MS};
        use droppen_proto::sig;

        struct Capture(Arc<Mutex<Vec<(String, String)>>>);
        impl LinkHost for Capture {
            fn renew_push_keys<'a>(&'a self, _paths: &'a Paths) -> futures_util::future::BoxFuture<'a, std::io::Result<usize>> {
                Box::pin(async { Ok(0) })
            }
            fn account_change(&self, _paths: Arc<Paths>, title: String, body: String) {
                self.0.lock().unwrap().push((title, body));
            }
        }

        let pushed = Arc::new(Mutex::new(Vec::new()));
        let mut a = hosted_account(Arc::new(Capture(pushed.clone())));
        let slot_key = MachineIdentity::from_seed(&[41; 32]);
        let rec_self = MachineIdentity::from_seed(&[42; 32]);
        let pk_by_thief = MachineIdentity::from_seed(&[43; 32]);
        let browser_by_thief = MachineIdentity::from_seed(&[44; 32]);
        let host_by_thief = MachineIdentity::from_seed(&[45; 32]);
        let rec_trusted = MachineIdentity::from_seed(&[46; 32]);
        let child_trusted = MachineIdentity::from_seed(&[47; 32]);

        {
            let mut names = a.shared.device_names.lock().unwrap();
            names.insert("d-rec-self".into(), "Linux · Firefox".into());
            names.insert("d-pk-by-thief".into(), "Windows · Edge".into());
            names.insert("d-browser-by-thief".into(), "Android · Chrome".into());
            names.insert("m-evil-host".into(), "Fake Studio Mac".into());
            names.insert("d-rec-trusted".into(), "Mac · Safari".into());
            names.insert("d-child-trusted".into(), "iPhone · Safari".into());
        }

        let mut t = 10_000u64;
        let cred_hash = [9; 32];
        let salt_nonce = [10; 32];
        let proof_body = passkey_proof_body(a.hub.account(), &a.hub.account_key(), &slot_key.sign_public(), "p-2", &cred_hash, &salt_nonce);
        let proof = sig::sign(slot_key.signing_key(), sig::PASSKEY_PROOF, &proof_body);
        let slot = a
            .hub
            .draft(
                Signer::Device("d-1".into()),
                Action::PasskeySlotSet(PasskeySlot {
                    slot: "p-2".into(),
                    key: slot_key.sign_public(),
                    proof,
                    cred_hash,
                    salt_nonce,
                    grants: 0,
                    self_activate: true,
                }),
                t,
            )
            .sign(a.d1.signing_key());
        a.hub.apply(&slot, &mut ChainClock::history()).unwrap();
        let rec_join = a
            .hub
            .draft(
                Signer::Recovery,
                Action::RecoveryJoin3(DeviceV3 {
                    id: "d-rec-self".into(),
                    sign_key: rec_self.sign_public(),
                    dh_key: rec_self.dh_public(),
                    flags: Flags { host: false, admin: true },
                }),
                t + 1,
            )
            .sign(&a.rk.signing);
        a.hub.apply(&rec_join, &mut ChainClock::history()).unwrap();
        let rec_trusted_join = a
            .hub
            .draft(
                Signer::Recovery,
                Action::RecoveryJoin3(DeviceV3 {
                    id: "d-rec-trusted".into(),
                    sign_key: rec_trusted.sign_public(),
                    dh_key: rec_trusted.dh_public(),
                    flags: Flags { host: false, admin: true },
                }),
                t + 2,
            )
            .sign(&a.rk.signing);
        a.hub.apply(&rec_trusted_join, &mut ChainClock::history()).unwrap();
        let pk_join = a
            .hub
            .draft(
                Signer::Passkey("p-2".into()),
                Action::AddDevice3(DeviceV3 {
                    id: "d-pk-by-thief".into(),
                    sign_key: pk_by_thief.sign_public(),
                    dh_key: pk_by_thief.dh_public(),
                    flags: Flags::NONE,
                }),
                t + 3,
            )
            .sign(slot_key.signing_key());
        a.hub.apply(&pk_join, &mut ChainClock::history()).unwrap();

        let t_join = t + 10;
        assert!(a.shared.state.lock().unwrap().absorb(&[slot, rec_join, rec_trusted_join, pk_join], t_join).error.is_none());

        // After 24h: `d-rec-self` self-activates (untrusted), then approves `d-pk-by-thief` and adds a browser + host.
        // Meanwhile genesis `d-1` approves `d-rec-trusted`, which adds `d-child-trusted`.
        t = t_join + RECOVERY_DELAY_MS + 10_000;
        let rec_act = a
            .hub
            .draft(Signer::Recovery, Action::ActivateRecovered("d-rec-self".into()), t)
            .sign(&a.rk.signing);
        a.hub.apply(&rec_act, &mut ChainClock::history()).unwrap();
        let approve_by_thief = a
            .hub
            .draft(Signer::Device("d-rec-self".into()), Action::ApproveDevice("d-pk-by-thief".into()), t + 1)
            .sign(rec_self.signing_key());
        a.hub.apply(&approve_by_thief, &mut ChainClock::history()).unwrap();
        let add_browser_by_thief = a
            .hub
            .draft(
                Signer::Device("d-rec-self".into()),
                Action::AddDevice3(DeviceV3 {
                    id: "d-browser-by-thief".into(),
                    sign_key: browser_by_thief.sign_public(),
                    dh_key: browser_by_thief.dh_public(),
                    flags: Flags { host: false, admin: true },
                }),
                t + 2,
            )
            .sign(rec_self.signing_key());
        a.hub.apply(&add_browser_by_thief, &mut ChainClock::history()).unwrap();
        let add_host_by_thief = a
            .hub
            .draft(
                Signer::Device("d-rec-self".into()),
                Action::AddDevice3(DeviceV3 {
                    id: "m-evil-host".into(),
                    sign_key: host_by_thief.sign_public(),
                    dh_key: host_by_thief.dh_public(),
                    flags: Flags { host: true, admin: false },
                }),
                t + 3,
            )
            .sign(rec_self.signing_key());
        a.hub.apply(&add_host_by_thief, &mut ChainClock::history()).unwrap();
        let host_key_commit = a
            .hub
            .draft(
                Signer::Device("d-rec-self".into()),
                Action::KeyEpochs(droppen_proto::chain::KeyCommits {
                    user: None,
                    machines: vec![(
                        "m-evil-host".into(),
                        droppen_proto::chain::KeyCommit {
                            epoch: 0,
                            hash: droppen_proto::chain::machine_key_commit(a.hub.account(), "m-evil-host", 0, &[0x45; 32]),
                        },
                    )],
                }),
                t + 4,
            )
            .sign(rec_self.signing_key());
        a.hub.apply(&host_key_commit, &mut ChainClock::history()).unwrap();

        let approve_trusted = a
            .hub
            .draft(Signer::Device("d-1".into()), Action::ApproveDevice("d-rec-trusted".into()), t + 5)
            .sign(a.d1.signing_key());
        a.hub.apply(&approve_trusted, &mut ChainClock::history()).unwrap();
        let add_child_trusted = a
            .hub
            .draft(
                Signer::Device("d-rec-trusted".into()),
                Action::AddDevice3(DeviceV3 {
                    id: "d-child-trusted".into(),
                    sign_key: child_trusted.sign_public(),
                    dh_key: child_trusted.dh_public(),
                    flags: Flags { host: false, admin: true },
                }),
                t + 6,
            )
            .sign(rec_trusted.signing_key());
        a.hub.apply(&add_child_trusted, &mut ChainClock::history()).unwrap();

        let rest = [
            rec_act,
            approve_by_thief.clone(),
            add_browser_by_thief.clone(),
            add_host_by_thief.clone(),
            host_key_commit,
            approve_trusted,
            add_child_trusted.clone(),
        ];
        assert!(a.shared.state.lock().unwrap().absorb(&rest, t + 60).error.is_none());

        {
            let st = a.shared.state.lock().unwrap();
            let chain = st.chain.as_ref().unwrap();
            assert!(!device_may_be_named(chain, "d-rec-self"));
            assert!(!device_may_be_named(chain, "d-pk-by-thief"), "approved by self-activated admin stays untrusted");
            assert!(!device_may_be_named(chain, "d-browser-by-thief"), "added by self-activated admin stays untrusted");
            assert!(!device_may_be_named(chain, "m-evil-host"), "host added by self-activated admin stays untrusted");
            assert!(device_may_be_named(chain, "d-rec-trusted"), "approved by genesis is trusted");
            assert!(device_may_be_named(chain, "d-child-trusted"), "added by genesis-approved admin is transitively trusted");
        }

        let names = collect_device_names(&a.shared);
        assert!(!names.contains_key("d-pk-by-thief"));
        assert!(!names.contains_key("d-browser-by-thief"));
        assert!(!names.contains_key("m-evil-host"));
        assert_eq!(names.get("d-rec-trusted").map(String::as_str), Some("Mac · Safari"));
        assert_eq!(names.get("d-child-trusted").map(String::as_str), Some("iPhone · Safari"));

        alert_account_changes(&a.shared, &[approve_by_thief, add_browser_by_thief, add_host_by_thief, add_child_trusted]);
        let bodies: Vec<String> = pushed.lock().unwrap().iter().map(|(_, b)| b.clone()).collect();
        assert_eq!(
            bodies,
            vec![
                "device d-pk-by-thief was approved by d-rec-self",
                "device d-browser-by-thief (can manage the account) was added by d-rec-self",
                "device m-evil-host (runs AI) was added by d-rec-self",
                "device iPhone · Safari (d-child-trusted) (can manage the account) was added by Mac · Safari (d-rec-trusted)",
            ]
        );
    }
}
