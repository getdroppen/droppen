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
pub(crate) use connection::{run, test_shared};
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
    /// Wall + monotonic clock pair used for clock-skew jump detection (injectable in tests).
    pub(crate) dual_clock: Arc<dyn droppen_proto::clock_skew::DualClock>,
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
    /// Active per-relay `clock_skew` refusals, keyed by relay id.
    pub(super) relay_clock_skews: Mutex<RelaySkewMap>,
    /// Renewing this device's identity key ([`super::rotation`]).
    pub(super) rotation: super::rotation::Rotation,
    /// Restarts the link in this process once a renewed key is in place.
    pub(super) restart: super::rotation::Restart,
    /// Other hosts' live copies (when the aggregator runs), read for their display names.
    pub(super) live: Option<Arc<crate::aggregator::live::LiveCopies>>,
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
    /// Machine-readable refusal code from the hub when `refused` is set (for
    /// example `"clock_skew"`).
    pub refusal_code: Option<String>,
    /// Estimated local clock offset from the hub in ms (`local_ms - server_time_ms`),
    /// set when sign-in was refused for `clock_skew`.
    pub clock_skew_ms: Option<i64>,
    /// The hub's reported Unix epoch clock in ms, set when sign-in was refused
    /// for `clock_skew`.
    pub server_time_ms: Option<u64>,
    /// Estimated local clock offset from a relay in ms (`local_ms - server_time_ms`),
    /// set when a relay refuses sign-in for `clock_skew` (e.g. local clock off by
    /// 1–5 min so the hub accepts while relays reject), and cleared once every
    /// affected relay signs in or stops.
    pub relay_clock_skew_ms: Option<i64>,
    /// The relay's reported Unix epoch clock in ms, set alongside `relay_clock_skew_ms`.
    pub relay_server_time_ms: Option<u64>,
}

/// Active per-relay `clock_skew` refusals, ordered by recency.
#[derive(Default)]
pub(super) struct RelaySkewMap {
    seq: u64,
    entries: HashMap<String, (u64, Option<i64>, Option<u64>)>,
}

impl RelaySkewMap {
    fn record(&mut self, relay_id: &str, local_ms: u64, server_time_ms: Option<u64>) -> (Option<i64>, Option<u64>) {
        self.seq = self.seq.wrapping_add(1);
        let skew = server_time_ms.map(|srv| droppen_proto::clock_skew::skew_ms(local_ms, srv));
        self.entries.insert(relay_id.to_string(), (self.seq, skew, server_time_ms));
        (skew, server_time_ms)
    }

    fn remove(&mut self, relay_id: &str) -> (Option<i64>, Option<u64>) {
        self.entries.remove(relay_id);
        self.entries
            .values()
            .max_by_key(|(seq, _, _)| *seq)
            .map(|&(_, skew, srv)| (skew, srv))
            .unwrap_or((None, None))
    }
}

/// Drop guard that clears a relay's active `clock_skew` entry whenever its
/// task exits (whether cancelled, removed from the directory, or aborted).
pub(super) struct RelaySkewGuard {
    shared: Arc<Shared>,
    id: String,
}

impl Drop for RelaySkewGuard {
    fn drop(&mut self) {
        self.shared.clear_relay_clock_skew(&self.id);
    }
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

    pub(super) fn set_health(&self, connected: bool, error: Option<String>) {
        let mut health = self.health.lock().expect("health");
        if health.connected != connected || health.since_ms == 0 {
            health.since_ms = now_ms_u64();
        }
        health.connected = connected;
        if connected {
            health.error = None;
            health.refused = None;
            health.refusal_code = None;
            health.clock_skew_ms = None;
            health.server_time_ms = None;
        } else if error.is_some() {
            health.error = error;
        }
    }

    pub(super) fn set_clock_skew(&self, message: String, local_ms: u64, server_time_ms: Option<u64>) {
        let mut health = self.health.lock().expect("health");
        if health.connected || health.since_ms == 0 {
            health.since_ms = local_ms;
        }
        health.connected = false;
        health.error = Some(message.clone());
        health.refused = Some(message);
        health.refusal_code = Some("clock_skew".into());
        health.clock_skew_ms = server_time_ms.map(|srv| droppen_proto::clock_skew::skew_ms(local_ms, srv));
        health.server_time_ms = server_time_ms;
    }

    pub(super) fn set_relay_clock_skew(&self, relay_id: &str, local_ms: u64, server_time_ms: Option<u64>) {
        let mut skews = self.relay_clock_skews.lock().expect("relay clock skews");
        let (skew, srv) = skews.record(relay_id, local_ms, server_time_ms);
        let mut health = self.health.lock().expect("health");
        health.relay_clock_skew_ms = skew;
        health.relay_server_time_ms = srv;
    }

    pub(super) fn clear_relay_clock_skew(&self, relay_id: &str) {
        let mut skews = self.relay_clock_skews.lock().expect("relay clock skews");
        let (skew, srv) = skews.remove(relay_id);
        let mut health = self.health.lock().expect("health");
        health.relay_clock_skew_ms = skew;
        health.relay_server_time_ms = srv;
    }

    pub(super) fn relay_skew_guard(self: &Arc<Self>, relay_id: &str) -> RelaySkewGuard {
        RelaySkewGuard {
            shared: self.clone(),
            id: relay_id.to_string(),
        }
    }

    pub(super) fn set_refused(&self, code: &str, message: String) {
        let mut health = self.health.lock().expect("health");
        health.refused = Some(message);
        health.refusal_code = Some(code.into());
        health.clock_skew_ms = None;
        health.server_time_ms = None;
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

#[cfg(feature = "test-support")]
impl Running {
    /// Record a relay-only `clock_skew` refusal on the running link's health (tests only).
    pub fn set_relay_clock_skew_for_test(&self, local_ms: u64, server_time_ms: Option<u64>) {
        self.shared.set_relay_clock_skew("test-relay", local_ms, server_time_ms);
    }

    /// Clear relay-only `clock_skew` fields on the running link's health (tests only).
    pub fn clear_relay_clock_skew_for_test(&self) {
        self.shared.clear_relay_clock_skew("test-relay");
    }

    /// Mark the hub connection state on the running link's health (tests only).
    pub fn set_connected_for_test(&self, connected: bool) {
        self.shared.set_health(connected, None);
    }
}

#[cfg(test)]
mod tests;
