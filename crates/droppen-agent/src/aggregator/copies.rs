//! Following the other devices' copies (local-aggregator §6.3, S1-5): this
//! computer, as a device of its account, keeps a current copy of every
//! host's index and status and of each one's newest sessions — readable
//! here while that host is off — in [`super::store`] (`copies.db`).
//!
//! It runs inside the hub link, beside [`super::controller`], and stops with
//! it. The controller hands it the keys it holds ([`KeyRing`], in memory
//! only); which streams it follows is [`super::access`]'s.
//!
//! - **One connection**: its own device session (minted with the machine
//!   key, as the controller's) and a `/v1/client` socket, signed in as a
//!   device. The link pings every 20 s; a minute without a word from the hub
//!   is a dead connection. Reconnects back off from 0.5 s to 30 s, with
//!   jitter. The hub refusing the session (401, `denied`) mints a new one;
//!   `device_removed` deletes `aggregator/` (as the controller does) and
//!   tries again only an hour later; `host_devices_off` ten minutes later.
//! - **Each stream** is a task of its own: `SUB` from its cursor — the last
//!   machine-signed head released, kept with the folded copy — through a
//!   [`Follower`]. Nothing a signed head does not cover is folded in. A
//!   record that does not open, a head that does not match, a session body
//!   that does not follow: that stream is read again from the start, with
//!   backoff; the copy it had stays meanwhile.
//! - **Pushes** on the same socket: `mail` wakes the controller (its own
//!   polling is the fallback); `presence` says which hosts are online.
//! - **Removal and narrowing purge**: a host the chain no longer lets this
//!   computer control, or whose keys it no longer holds, loses its rows at
//!   once; the aggregator turned off, the computer disconnected or removed
//!   deletes `aggregator/` — the store refuses every write after that, and
//!   this task drops what it holds.
//!
//! Nothing it logs carries content or keys: host ids, kinds, sequence
//! numbers and error kinds only.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use gotcha_core::Schematic;
use droppen_base::backoff::Backoff;
use droppen_client::follow::Follower;
use droppen_client::streams::{IndexCopy, Pages};
use droppen_client::HubUrl;
use droppen_proto::clock_skew::{ClockJumpDetector, ClockSkewBackoff, DualClock, SystemDualClock};
use droppen_proto::identity::MachineIdentity;
use droppen_proto::record::{SignedHead, StreamId};
use serde::{Deserialize, Serialize};
use tokio::sync::{watch, Notify};
use tokio_util::sync::CancellationToken;
use zeroize::{Zeroize, Zeroizing};

use super::access::Want;
use super::live::LiveCopies;
use super::{Enrollment, Switch, View};
use droppen_instance::paths::Paths;

mod follow;
mod live;
mod state;

use state::{Copies, CopiesWait};
// The submodules' code names these through `super::`, as it did when it was here.
use super::{forget_all, holds_named_keys, hub, keys, store, traffic};

#[cfg(test)]
use super::live::Key;
#[cfg(test)]
use super::store::{CopyStore, Kind, Row};
#[cfg(test)]
use droppen_client::link::Link;
#[cfg(test)]
use follow::{started, Start};
#[cfg(test)]
use live::Live;
#[cfg(test)]
use serde_json::Value;
#[cfg(test)]
use state::Sub;
#[cfg(test)]
use tokio::sync::mpsc;

/// A session copy larger than this (its folded JSON) is not kept: its row
/// says so, and it is not followed again until the next run.
pub const MAX_SESSION_BYTES: usize = 8 * 1024 * 1024;
/// The hub is taken for gone after this long without a word.
const SILENT_FOR: Duration = Duration::from_secs(60);
/// Reconnecting backs off between these.
const BACKOFF_MIN: Duration = Duration::from_millis(500);
const BACKOFF_MAX: Duration = Duration::from_secs(30);
/// A connection that lasted this long resets the backoff.
const STABLE_AFTER: Duration = Duration::from_secs(30);
/// `host_devices_off`: asked again this much later.
const REFUSED_EVERY: Duration = Duration::from_secs(10 * 60);
/// `device_removed`: asked again only this much later, quietly.
const REMOVED_EVERY: Duration = Duration::from_secs(60 * 60);
/// With nothing to follow (or not allowed to), look again this often.
const IDLE_EVERY: Duration = Duration::from_secs(5);
/// Copies are written at most this often (each stream's newest state).
const FLUSH_EVERY: Duration = Duration::from_millis(200);
/// A stream read again after an error waits between these.
const REBUILD_MIN: Duration = Duration::from_secs(2);
const REBUILD_MAX: Duration = Duration::from_secs(5 * 60);
/// A session copy is written at most this often (its first write at once):
/// a busy session would otherwise rewrite its whole copy with every turn.
const SESSION_WRITE_EVERY: Duration = Duration::from_secs(10);
/// A head over nothing new (a heartbeat) refreshes how current a copy is
/// known to be at most this often.
const FRESH_EVERY: Duration = Duration::from_secs(60);
/// Mint a new device session this long before the one held expires.
const RENEW_BEFORE_MS: u64 = 5 * 60 * 1000;

/// Machine-key epochs and keys, zeroed when dropped.
#[derive(Default, Clone, PartialEq, Eq)]
pub struct Keys(pub Vec<(u32, [u8; 32])>);

impl Drop for Keys {
    fn drop(&mut self) {
        for (_, key) in self.0.iter_mut() {
            key.zeroize();
        }
    }
}

impl std::fmt::Debug for Keys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.0.iter().map(|(e, _)| e)).finish()
    }
}

/// The other hosts' machine keys the controller holds, as it hands them over
/// (in memory only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyRing {
    /// The account they are of.
    pub account: String,
    /// The device (this computer) they were sealed to.
    pub device: String,
    /// Host → its epochs held.
    pub hosts: BTreeMap<String, Keys>,
}

/// What this computer holds of one device's copy (S1-5): counts and times,
/// never content.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct AggregatorCopy {
    /// Sessions in its index, as copied (`null`: no index yet).
    pub index_rows: Option<u64>,
    /// When its agent last listed them (ms).
    pub index_as_of_ms: Option<u64>,
    /// When its agent last signed its status (ms).
    pub status_at_ms: Option<u64>,
    /// Sessions copied here (its newest).
    pub sessions: u64,
    /// Whether it is online now (`null`: not known).
    pub online: Option<bool>,
}

/// What the copies task reports.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    /// Its connection is up.
    pub connected: bool,
    /// Every host followed.
    pub hosts: BTreeMap<String, AggregatorCopy>,
    /// Why the last connection failed or ended.
    pub error: Option<String>,
}

/// What it needs from the link it runs in.
pub struct Env {
    /// The instance's paths.
    pub paths: Paths,
    /// The machine key: this device's one identity.
    pub identity: Arc<MachineIdentity>,
    /// The link's enrollment, with its verified chain.
    pub enrollment: Arc<dyn Enrollment>,
    /// The owner's switch, asked each round and before each write.
    pub switch: Arc<dyn Switch>,
    /// Bumped whenever the chain advanced.
    pub chain: watch::Receiver<u64>,
    /// The keys, from the controller.
    pub keys: watch::Receiver<Option<Arc<KeyRing>>>,
    /// Wakes the controller (mail for this device).
    pub nudge: Arc<Notify>,
    /// The link's token (a child of it).
    pub cancel: CancellationToken,
    /// Where it reports to.
    pub status: Arc<Mutex<Status>>,
    /// Where the copies are published for the local gateway (S1-7).
    pub live: Arc<LiveCopies>,
    /// Asks the link to sync the chain from the hub once: a stream that
    /// stops being readable may be one whose host renewed its identity key
    /// before this computer's chain heard (`docs/host-identity-rotation.md`
    /// §5.4) — the chain moving makes it read again under the new key.
    pub resync: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Whether the device role may sign in now ([`super::SignInGate`]);
    /// `None`: always.
    pub may_sign_in: Option<super::SignInGate>,
}

/// A host followed now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Host {
    /// Its id.
    pub id: String,
    /// Its Ed25519 key now (what signs its heads): the only key anything from
    /// the network is taken under.
    pub machine_key: [u8; 32],
    /// The Ed25519 keys it renewed away from (`RotateHostKey`), oldest first:
    /// a position stored here, verified when it was stored, may carry one
    /// (`docs/host-identity-rotation.md` §5.4).
    pub retired: Vec<[u8; 32]>,
    /// The Ed25519 key it joined with (`keys_at` the entry that added it):
    /// what a stored position from before `copies.db` kept its key was
    /// verified under — they all predate any renewal ([`resume_key`]).
    pub first_key: [u8; 32],
    /// Its epochs held.
    pub keys: Keys,
}

/// The key a stored position of `host` is checked under again: the one
/// recorded with it (`head_key`) — or, for a row from before that was kept,
/// the key the host joined with, never any other of its retired keys: such
/// rows were all verified before any renewal could exist.
pub(super) fn resume_key(host: &Host, head_key: Option<[u8; 32]>) -> [u8; 32] {
    head_key.unwrap_or(host.first_key)
}

/// Each host's identity key now, for the gateway ([`LiveCopies::set_signers`]).
fn signers(hosts: &[Host]) -> Vec<(String, [u8; 32])> {
    hosts.iter().map(|h| (h.id.clone(), h.machine_key)).collect()
}

/// The hosts this computer may follow: accepting its control (D2), with
/// keys held — never itself.
pub(super) fn followed(view: &View, ring: &KeyRing) -> Vec<Host> {
    view.chain
        .hosts_admitting(&view.me)
        .filter(|h| h.info.id != view.me)
        .filter_map(|h| {
            let keys = ring.hosts.get(&h.info.id).filter(|k| !k.0.is_empty())?;
            Some(Host {
                id: h.info.id.clone(),
                machine_key: h.info.sign_key,
                retired: h.retired.iter().map(|r| r.sign_key).collect(),
                first_key: view.chain.keys_at(&h.info.id, h.added_seq).map_or(h.info.sign_key, |k| k.sign_key),
                keys: keys.clone(),
            })
        })
        .collect()
}

pub(super) use super::fold::{Fold, FoldError};

/// A copy as it stands (after the catch-up, then after each head).
struct Copied {
    want: Want,
    head: Option<SignedHead>,
    /// The host's key `head` was verified under ([`Follower::head_key`]):
    /// the key it is checked under again when the copy carries on.
    head_key: Option<[u8; 32]>,
    at_ms: Option<u64>,
    state: String,
    index: Option<IndexCopy>,
}

/// The copy `follower` stands at, as a stream's task tells it: its position
/// and the key that position was verified under — for the position it
/// resumed from, until the host signs a newer one, the key it was stored
/// under, which the host may have renewed away from since.
fn copied(want: &Want, follower: &Follower, state: String, index: Option<IndexCopy>) -> Copied {
    Copied {
        want: want.clone(),
        head: follower.head().cloned(),
        head_key: follower.head_key(),
        at_ms: follower.freshest_ms(),
        state,
        index,
    }
}

/// What a stream's task tells the copies task.
enum Update {
    /// The copy as it stands.
    State(Box<Copied>),
    /// The hub has no such stream (yet).
    Missing { want: Want },
    /// It stopped: read it again later.
    Failed { want: Want, error: String, unauthorized: bool },
    /// A session copy over [`MAX_SESSION_BYTES`].
    TooLarge { want: Want },
    /// A heartbeat: the copy is unchanged, and current as of this head.
    Fresh { want: Want, head: SignedHead, at_ms: Option<u64> },
}

/// What a stream's task sends: the host identity key it verifies heads
/// under, and the update.
type Report = ([u8; 32], Update);

/// Where a stream's task fetches pages: the device session, renewed in place.
#[derive(Clone)]
struct PageSource {
    http: reqwest::Client,
    hub: HubUrl,
    token: Arc<RwLock<Zeroizing<String>>>,
}

impl PageSource {
    async fn fetch(&self, stream: &StreamId, hash: &[u8; 32]) -> Result<Vec<u8>, String> {
        let token = Zeroizing::new(self.token.read().expect("token").to_string());
        Pages {
            http: &self.http,
            hub: &self.hub,
            token: &token,
        }
        .fetch(stream, hash)
        .await
    }
}

/// Run the copies task until `env.cancel`.
pub async fn run(env: Env) {
    run_with_clock(env, Arc::new(SystemDualClock)).await;
}

pub(crate) async fn run_with_clock<C: DualClock>(env: Env, clock: C) {
    let mut skew_backoff = ClockSkewBackoff::new();
    let mut detector = ClockJumpDetector::with_clock(clock);
    let env_interest = env.live.interest();
    let mut c = Copies {
        env,
        store: None,
        backoff: Backoff::new(BACKOFF_MIN, BACKOFF_MAX, STABLE_AFTER),
        quiet_until: None,
        parked: None,
        session: None,
        failures: HashMap::new(),
        too_large: HashSet::new(),
        http: None,
        interest: env_interest,
    };
    let cancel = c.env.cancel.clone();
    loop {
        if cancel.is_cancelled() {
            break;
        }
        // A round may wait on the hub (signing in, connecting): the link's
        // token ends it there too.
        let wait = tokio::select! {
            wait = c.round(&mut skew_backoff) => wait,
            () = cancel.cancelled() => break,
        };
        if c.env.cancel.is_cancelled() {
            break;
        }
        match wait {
            CopiesWait::Normal(wait) => {
                if wait.is_zero() {
                    continue;
                }
                tokio::select! {
                    () = tokio::time::sleep(wait) => {}
                    changed = c.env.keys.changed() => if changed.is_err() { break },
                    changed = c.env.chain.changed() => if changed.is_err() { break },
                    () = c.env.cancel.cancelled() => break,
                }
            }
            CopiesWait::ClockSkew { local_ms, server_time_ms } => {
                let refusal = crate::clock_skew::SkewRefusal {
                    role: "aggregator-copies",
                    local_ms,
                    server_time_ms,
                    message: "clock_skew",
                };
                let (switch, enrollment, keys) = (&c.env.switch, &c.env.enrollment, &mut c.env.keys);
                let keys_cleared = async { while keys.changed().await.is_ok() && keys.borrow().is_some() {} };
                if crate::clock_skew::wait_after_clock_skew_until(
                    refusal,
                    &mut skew_backoff,
                    &mut detector,
                    &c.env.cancel,
                    keys_cleared,
                    || !switch.is_on() || enrollment.view().is_none(),
                )
                .await
                    == crate::clock_skew::WaitOutcome::Cancelled
                {
                    break;
                }
            }
        }
    }
    c.drop_all();
}

#[cfg(test)]
mod tests;
