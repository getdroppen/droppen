//! What an enrolled agent remembers between runs: which hub and account, the
//! trust root it pinned, the device chain it has verified (with its own
//! first sightings of each entry), the replay guard, the attestations it holds,
//! which machine-key epochs it has and which devices ever opened a channel to
//! it ([`Controllers`]).
//!
//! Two files in `<instance dir>/agent/`, both 0600 in a 0700 directory and
//! written atomically:
//!
//! - `state.json` — everything above except key material. The chain is kept
//!   whole and **re-verified from genesis on every load** against the pinned
//!   root, so a tampered file is refused, not trusted.
//! - `machine-keys.json` — the `MK` epochs, hex. Secret, like the machine seed
//!   next to it ([`super::FileSeedStore`]).
//!
//! A missing `state.json` means "not enrolled", and then nothing in this
//! module runs: the server is a single-machine server.
//!
//! The state in memory and what changes it are here, with deleting an
//! enrollment's files. `storage` finds both files, has the lock guarding
//! `state.json` updates and deletion, reads and writes `state.json`, and
//! reads and writes the machine keys in `machine-keys.json`; `models` has
//! the plain shapes, `state.json`'s and those the link and the status
//! stream read.

mod models;
mod storage;

use std::collections::BTreeMap;
use std::path::PathBuf;

use droppen_proto::chain::{Attestation, ChainClock, ChainState, Entry, TrustRoot};
use droppen_proto::noise::ReplayGuard;
use rand::RngCore;

use super::AgentFiles;
use droppen_base::text::hex;

use models::Noted;
pub(crate) use models::SaveError;
pub use models::{Absorbed, Alarm, Controller, Controllers, Recorded, RotationNote};

// `storage` names `super::enroll::BeginError`, which resolves here.
use super::enroll;
// The target of the `super::dispute` doc link in `models`.
#[cfg(doc)]
use super::dispute;

// What `tests` reaches through `use super::*`.
#[cfg(test)]
use droppen_base::text::unhex;

fn random_enroll_nonce() -> String {
    let mut bytes = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    hex(&bytes)
}

/// The most alarms kept (the newest).
pub const MAX_ALARMS: usize = 8;
/// The longest alarm text kept.
pub const MAX_ALARM_TEXT: usize = 300;
/// The most account changes kept for the status stream (the newest).
pub const MAX_CHANGES: usize = 8;
/// The same alarm again within this long is not raised again.
pub const ALARM_REPEAT_MS: u64 = 60 * 60 * 1000;
/// At most this many alarms of any kind within [`ALARM_REPEAT_MS`]: alarms
/// whose text varies (another device id, another seq) cannot flood every
/// device's notifications.
pub const MAX_ALARMS_PER_WINDOW: usize = 4;

/// The most devices [`AgentState::note_controller`] keeps; one more evicts
/// the one seen first, and the record starts again at the chain seq of then.
pub const MAX_CONTROLLERS: usize = 256;

/// The agent's state, verified.
pub struct AgentState {
    /// The hub's origin, as enrolled with.
    pub hub: String,
    /// The account this machine belongs to.
    pub account: String,
    /// This machine's id in the account.
    pub machine: String,
    /// The pinned trust root: the code's fingerprint, then genesis too.
    pub root: TrustRoot,
    /// `None` only while an enrollment waits for its "add machine" entry.
    pub chain: Option<ChainState>,
    /// This agent's own clock: first sightings of chain entries.
    pub clock: ChainClock,
    /// The newest attestation from each device.
    pub attestations: BTreeMap<String, Attestation>,
    /// The newest machine-key epoch held, if any.
    pub mk_epoch: Option<u32>,
    /// The name devices show for this machine, if a device set one.
    pub display_name: Option<String>,
    /// The newest alarms ([`Alarm`]), oldest first.
    pub alarms: Vec<Alarm>,
    /// The newest changes to who is in the account (machines and devices
    /// added or removed, recovery joins…), oldest first; published in the
    /// status stream so every device reads what this machine saw.
    pub changes: Vec<Alarm>,
    /// When this machine learnt it was removed from the account (see
    /// [`AgentState::removed`]).
    pub removed_ms: Option<u64>,
    /// Its identity renewals ([`RotationNote`]).
    pub rotation: RotationNote,
    /// Every device whose handshake it accepted → when it first did.
    controllers: BTreeMap<String, u64>,
    /// The chain seq from which `controllers` is complete ([`Controllers`]),
    /// and when.
    controllers_from: u64,
    controllers_from_ms: u64,
    /// The first seq this agent saw arrive live; history before it is taken
    /// as it is (see [`ChainClock`]).
    live_from: u64,
    replay: Vec<(String, [u8; 32], u64)>,
    replay_complete: bool,
    enrolled_ms: u64,
    /// Per-enrollment random identifier (see `StateFile::enroll_nonce`).
    enroll_nonce: Option<String>,
    /// Whether this state was loaded from an existing `state.json` on disk:
    /// a loaded state refuses to recreate `state.json` if it was removed
    /// (unenrolled or forgotten) underneath it.
    from_disk: bool,
    /// The account's only admin as of each chain seq where an open channel
    /// asked (`agent::link`), with the hash of the entry it was worked out on:
    /// entries do not change under a seq, so it is worked out once. Not saved.
    pub(crate) sole_admins: std::sync::Mutex<BTreeMap<u64, ([u8; 32], Option<String>)>>,
    /// A test's hook between noting a device and saving it
    /// ([`AgentState::record_controller`]): what a concurrent handshake can
    /// see in between, if anything.
    #[cfg(test)]
    pub(crate) between_note_and_save: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
}

impl AgentState {
    /// A new enrollment: nothing verified yet but the pinned fingerprint.
    pub fn enrolling(hub: &str, account: &str, machine: &str, fingerprint: [u8; 16], now_ms: u64) -> Self {
        Self {
            hub: hub.into(),
            account: account.into(),
            machine: machine.into(),
            root: TrustRoot::from_fingerprint(fingerprint),
            chain: None,
            clock: ChainClock::live(now_ms, 0),
            attestations: BTreeMap::new(),
            mk_epoch: None,
            display_name: None,
            alarms: Vec::new(),
            changes: Vec::new(),
            removed_ms: None,
            rotation: RotationNote::default(),
            controllers: BTreeMap::new(),
            // Nothing can have been accepted before enrollment: the record is whole.
            controllers_from: 0,
            controllers_from_ms: now_ms,
            live_from: 0,
            replay: Vec::new(),
            // Nothing can have been accepted before enrollment.
            replay_complete: true,
            enrolled_ms: now_ms,
            enroll_nonce: Some(random_enroll_nonce()),
            from_disk: false,
            sole_admins: Default::default(),
            #[cfg(test)]
            between_note_and_save: None,
        }
    }

    /// The per-enrollment nonce written into `state.json` (`None` only for
    /// state files written before nonces existed).
    pub fn enroll_nonce(&self) -> Option<&str> {
        self.enroll_nonce.as_deref()
    }

    /// Whether the chain names this machine as a current device of the
    /// account (enrollment is complete) — whether or not it runs AI now: a
    /// member that stopped running AI (chain v3 `SetHost false`) is still
    /// enrolled ([`AgentState::not_hosting`]), and nothing takes it for an
    /// enrollment waiting for a device.
    pub fn enrolled(&self) -> bool {
        self.chain.as_ref().is_some_and(|c| c.device(&self.machine).is_some())
    }

    /// Whether this machine runs AI in its account now (a current host): only
    /// then does it write its encrypted streams and accept channels.
    pub fn hosting(&self) -> bool {
        self.chain.as_ref().is_some_and(|c| c.machine(&self.machine).is_some())
    }

    /// Whether this machine's own chain removed it (`RemoveMachine` or
    /// `RemoveDevice3` naming it).
    pub fn removed_in_chain(&self) -> bool {
        self.chain
            .as_ref()
            .and_then(|c| c.device_record(&self.machine))
            .is_some_and(|d| d.status == droppen_proto::chain::DeviceStatus::Removed)
    }

    /// Whether this machine is in its chain but no longer runs AI (chain v3
    /// `SetHost false`): it writes no streams and accepts no channels, but
    /// is still a device of the account — its state stays, and it runs AI
    /// again once the chain makes it a host again.
    pub fn not_hosting(&self) -> bool {
        self.enrolled() && !self.hosting()
    }

    /// Whether this machine was removed from the account: only ever by its
    /// own verified chain (`RemoveMachine` naming it). A hub refusing its
    /// sign-in is not a removal — a hub that lies, or is wrong, could
    /// otherwise turn a healthy machine off for good.
    pub fn removed(&self) -> bool {
        self.removed_in_chain()
    }

    /// Mark this machine removed (once); `true` when that is news.
    pub fn mark_removed(&mut self, now_ms: u64) -> bool {
        if self.removed_ms.is_some() {
            return false;
        }
        self.removed_ms = Some(now_ms);
        true
    }

    /// Whether the chain added this machine with exactly `sign`/`dh` (an
    /// enrollment completing with other keys is refused, not served).
    pub fn keys_match(&self, sign: &[u8; 32], dh: &[u8; 32]) -> bool {
        self.chain
            .as_ref()
            .and_then(|c| c.device(&self.machine))
            .is_some_and(|m| &m.info.sign_key == sign && &m.info.dh_key == dh)
    }

    /// Keep an account change (newest last, at most [`MAX_CHANGES`]).
    pub fn note_change(&mut self, now_ms: u64, what: &str) {
        self.changes.push(Alarm {
            at_ms: now_ms,
            what: what.chars().take(MAX_ALARM_TEXT).collect(),
        });
        let excess = self.changes.len().saturating_sub(MAX_CHANGES);
        self.changes.drain(..excess);
    }

    /// Record that `device`'s handshake was accepted (a channel opens, on the
    /// hub, a relay or a direct path) and save the state — its replay guard
    /// with it — before the reply leaves, so a device that got in is never
    /// missing from the record on disk. Noting, saving and (when the save
    /// fails) taking the note back are one step under whatever lock holds
    /// this state: what is in memory is only ever what was saved, so "on the
    /// record already" never means another handshake's note that is not on
    /// disk (concurrent hub, relay and direct admissions).
    pub fn record_controller(&mut self, files: &AgentFiles, device: &str, now_ms: u64) -> Recorded {
        let noted = self.note_controller(device, now_ms);
        #[cfg(test)]
        if let Some(hook) = self.between_note_and_save.clone() {
            hook();
        }
        match (self.save_checked(files), noted) {
            (Ok(()), Some(_)) => Recorded::New,
            (Ok(()), None) => Recorded::Known,
            (Err(SaveError::Stale(error)), Some(noted)) => {
                self.unnote_controller(noted);
                Recorded::Stale(error)
            }
            (Err(SaveError::Stale(error)), None) => Recorded::Stale(error),
            (Err(SaveError::Io(error)), Some(noted)) => {
                self.unnote_controller(noted);
                Recorded::Unsaved(error)
            }
            (Err(SaveError::Io(error)), None) => Recorded::KnownUnsaved(error),
        }
    }

    /// Note `device` among those that opened a channel; what changed when
    /// that is news — a device not seen before — to take back with
    /// [`AgentState::unnote_controller`]. At [`MAX_CONTROLLERS`] the device
    /// seen first makes room, and the record says it is complete only from
    /// the chain's seq now on. Only [`AgentState::record_controller`] calls
    /// it, with the save.
    fn note_controller(&mut self, device: &str, now_ms: u64) -> Option<Noted> {
        if self.controllers.contains_key(device) {
            return None;
        }
        let mut noted = Noted {
            device: device.to_string(),
            evicted: Vec::new(),
            from: self.controllers_from,
            from_ms: self.controllers_from_ms,
        };
        while self.controllers.len() >= MAX_CONTROLLERS {
            let first = self
                .controllers
                .iter()
                .min_by_key(|(id, at)| (**at, (*id).clone()))
                .map(|(id, at)| (id.clone(), *at));
            let Some(first) = first else { break };
            self.controllers.remove(&first.0);
            noted.evicted.push(first);
            self.controllers_from = self.controllers_from.max(self.seq().unwrap_or(0));
            self.controllers_from_ms = now_ms;
        }
        self.controllers.insert(device.to_string(), now_ms);
        Some(noted)
    }

    /// Take back a [`AgentState::note_controller`] that could not be saved
    /// (in the same step: nothing else changed the record in between).
    fn unnote_controller(&mut self, noted: Noted) {
        self.controllers.remove(&noted.device);
        for (id, at) in noted.evicted {
            self.controllers.entry(id).or_insert(at);
        }
        self.controllers_from = noted.from;
        self.controllers_from_ms = noted.from_ms;
    }

    /// Which devices ever opened a channel to this machine, with this
    /// agent's chain as it is now; `None` before it has a chain.
    pub fn controllers(&self) -> Option<Controllers> {
        let chain = self.chain.as_ref()?;
        Some(Controllers {
            from: self.controllers_from,
            from_ms: self.controllers_from_ms,
            seq: chain.seq(),
            devices: self
                .controllers
                .iter()
                .map(|(id, at)| Controller {
                    id: id.clone(),
                    first_ms: *at,
                })
                .collect(),
        })
    }

    /// The device chain's seq and how many current devices and machines it
    /// lists, for `agent status` and the local API.
    pub fn summary(&self) -> Option<(u64, usize, usize)> {
        let chain = self.chain.as_ref()?;
        let devices = chain.devices().filter(|d| d.is_active() && !d.host).count();
        let machines = chain.devices().filter(|d| d.is_current_host()).count();
        Some((chain.seq(), devices, machines))
    }

    /// When the enrollment began (the hub assigned the machine id).
    pub fn enrolled_ms(&self) -> u64 {
        self.enrolled_ms
    }

    /// Apply chain entries from the hub (or a device). The first batch must
    /// start at genesis and verify against the pinned fingerprint, which then
    /// pins the genesis hash too; later batches apply as far as they verify
    /// ([`ChainState::merge_partial`]).
    ///
    /// What took effect is reported even when the batch stops short: the
    /// caller alerts about every entry in `news`, closes the channels of
    /// devices it removed and saves — a join followed by a spoiled entry, or
    /// by a self-activation that is too early here, is still a join.
    pub fn absorb(&mut self, entries: &[Entry], now_ms: u64) -> Absorbed {
        self.clock.set_now(now_ms);
        match &mut self.chain {
            Some(chain) => {
                let before = chain.seq();
                let merged = chain.merge_partial(entries, &mut self.clock);
                Absorbed {
                    applied: merged.applied,
                    news: chain.entries_after(Some(before)).to_vec(),
                    error: merged.error,
                }
            }
            None => {
                let refused = |error| Absorbed {
                    applied: 0,
                    news: Vec::new(),
                    error: Some(error),
                };
                // The history before enrollment is the account that let this
                // machine in; only what arrives from now on is gated by time.
                let live_from = entries.last().map_or(0, |e| e.seq() + 1);
                let mut clock = ChainClock::live(now_ms, live_from);
                let chain = match ChainState::verify_rooted(entries, &self.root, &mut clock) {
                    Ok(chain) => chain,
                    Err(error) => return refused(error),
                };
                if chain.account() != self.account {
                    return refused(droppen_proto::chain::ChainError::WrongAccount { seq: 0 });
                }
                self.clock = clock;
                self.live_from = live_from;
                self.root = self.root.pinned_to(&chain);
                let n = chain.entries().len();
                self.chain = Some(chain);
                // History, not news: nothing in it is an alert.
                Absorbed {
                    applied: n,
                    news: Vec::new(),
                    error: None,
                }
            }
        }
    }

    /// The chain entries after seq `seq` (`None`: all), as this view has them.
    pub fn entries_after(&self, seq: Option<u64>) -> Vec<Entry> {
        self.chain.as_ref().map(|c| c.entries_after(seq).to_vec()).unwrap_or_default()
    }

    /// The view's seq, if it has a chain.
    pub fn seq(&self) -> Option<u64> {
        self.chain.as_ref().map(ChainState::seq)
    }

    /// Note an alarm (a chain that conflicts with this agent's) to tell every
    /// device about. `false` when the same alarm was noted within
    /// [`ALARM_REPEAT_MS`] (a hub serving a fork on every reconnect raises it
    /// once an hour, not once a reconnect).
    pub fn note_alarm(&mut self, now_ms: u64, what: &str) -> bool {
        let recent = |a: &&Alarm| now_ms.saturating_sub(a.at_ms) < ALARM_REPEAT_MS;
        if self.alarms.iter().filter(recent).any(|a| a.what == what) {
            return false;
        }
        if self.alarms.iter().filter(recent).count() >= MAX_ALARMS_PER_WINDOW {
            tracing::warn!("ALARM (not raised again: {MAX_ALARMS_PER_WINDOW} alarms within the hour already): {what}");
            return false;
        }
        self.alarms.push(Alarm {
            at_ms: now_ms,
            what: what.chars().take(MAX_ALARM_TEXT).collect(),
        });
        let excess = self.alarms.len().saturating_sub(MAX_ALARMS);
        self.alarms.drain(..excess);
        true
    }

    /// Keep the newest attestation per device that checks out against the
    /// chain (or is from beyond it — catching up will tell).
    pub fn attest(&mut self, att: Attestation) -> bool {
        let Some(chain) = &self.chain else { return false };
        match chain.check_attestation(&att) {
            Ok(()) | Err(droppen_proto::chain::ChainError::Behind { .. }) => {}
            Err(_) => return false,
        }
        let newer = self.attestations.get(&att.device).is_none_or(|old| old.time_ms <= att.time_ms);
        if newer {
            self.attestations.insert(att.device.clone(), att);
        }
        newer
    }

    /// Every attestation held, for a handshake's freshness check.
    pub fn attestation_list(&self) -> Vec<Attestation> {
        self.attestations.values().cloned().collect()
    }

    /// The replay guard for this run. The saved one is complete — the link
    /// saves it before a handshake reply leaves — so it needs none of the
    /// start-up refusal window a guard with no memory has
    /// ([`ReplayGuard::after_restart`]), which only state from before that
    /// rule gets.
    pub fn replay_guard(&self, now_ms: u64) -> ReplayGuard {
        if !self.replay_complete {
            return ReplayGuard::after_restart(now_ms);
        }
        let mut guard = ReplayGuard::new(
            droppen_proto::noise::DEFAULT_PAST_WINDOW_MS,
            droppen_proto::noise::DEFAULT_FUTURE_WINDOW_MS,
            droppen_proto::noise::DEFAULT_PER_DEVICE,
            0,
        );
        guard.restore(self.replay.iter().cloned());
        guard
    }

    /// Remember the replay guard's contents (saved with the rest).
    pub fn save_guard(&mut self, guard: &ReplayGuard) {
        self.replay = guard.snapshot();
        self.replay_complete = true;
    }
}

impl AgentFiles {
    /// What an earlier enrollment of this instance left that is not the new
    /// one's: its machine keys (`machine-keys.json`) and its streams' store
    /// (`streams.db`). A new enrollment mints a new machine id with new keys;
    /// the old file's epochs must never be what the writer seals under.
    /// Gone files are fine.
    pub(crate) fn forget_enrollment_leftovers(&self) -> Result<(), String> {
        let store = self.streams_db();
        // The process's connection to the old store goes with it, or the next
        // open would hand it back (the file deleted, its rows not).
        droppen_instance::db::forget(&store);
        let mut leftovers = vec![self.keys(), store.clone()];
        for suffix in ["-wal", "-shm"] {
            let mut name = store.clone().into_os_string();
            name.push(suffix);
            leftovers.push(PathBuf::from(name));
        }
        for path in leftovers {
            match std::fs::remove_file(&path) {
                Ok(()) => tracing::info!(path = %path.display(), "removed what an earlier enrollment left"),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("{}: {e}", path.display())),
            }
        }
        Ok(())
    }

    fn forget_enrollment_unlocked(&self) -> Result<(), String> {
        self.forget_enrollment_leftovers()?;
        match std::fs::remove_file(self.state()) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }

    /// Delete an enrollment's state (and what it left), keeping the machine key.
    pub fn forget_enrollment(&self) -> Result<(), String> {
        let _lock = self.lock_state()?;
        self.forget_enrollment_unlocked()
    }

    /// Delete an unconfirmed enrollment's state (and what it left) under
    /// [`AgentFiles::state_lock`], only when on-disk `state.json` is still
    /// waiting for a device (`!enrolled() && !removed()`) and — when
    /// `expected_nonce` is given — still belongs to that enrollment.
    /// Returns `true` when state was removed.
    pub fn forget_enrollment_matching(&self, expected_nonce: Option<&str>) -> Result<bool, String> {
        let _lock = self.lock_state()?;
        let Some(st) = AgentState::load(self)? else {
            return Ok(false);
        };
        if st.enrolled() || st.removed() {
            return Ok(false);
        }
        if expected_nonce.is_some_and(|want| st.enroll_nonce() != Some(want)) {
            return Ok(false);
        }
        self.forget_enrollment_unlocked()?;
        Ok(true)
    }

    /// Delete `agent/` and everything in it (no-op when it is not there) — but
    /// a dispute statement the hub has not taken yet ([`super::dispute`]): the
    /// only evidence that this device's key was replaced elsewhere, signed and
    /// holding no secret, kept and still delivered until the hub has it. The
    /// link — and with it the streams' writer — must be stopped first; the
    /// process's connection to `streams.db` is dropped here, before the file.
    pub fn unenroll(&self) -> Result<(), String> {
        droppen_instance::db::forget(&self.streams_db());
        let dir = self.0.clone();
        if !dir.exists() {
            return Ok(());
        }
        let _lock = self.lock_state()?;
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(format!("{}: {e}", dir.display())),
        };
        let mut kept = 0usize;
        for entry in entries {
            let entry = entry.map_err(|e| format!("{}: {e}", dir.display()))?;
            let path = entry.path();
            let is_dir = entry.file_type().map_err(|e| format!("{}: {e}", path.display()))?.is_dir();
            if !is_dir && super::dispute::is_pending_statement(&path) {
                kept += 1;
                continue;
            }
            let removed = if is_dir {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
            match removed {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("{}: {e}", path.display())),
            }
        }
        if kept == 0 {
            match std::fs::remove_dir(&dir) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("{}: {e}", dir.display())),
            }
            tracing::info!(dir = %dir.display(), "unenrolled: the agent's files are gone");
        } else {
            super::sync_dir(&dir.join("."));
            tracing::warn!(dir = %dir.display(), kept, "unenrolled: the agent's files are gone but the dispute statements the hub does not have yet");
        }
        Ok(())
    }
}

/// The link's agent state as the device role reads it: what fills the
/// aggregator's [`crate::aggregator::Enrollment`] port.
pub(crate) struct LinkEnrollment(pub(crate) std::sync::Arc<std::sync::Mutex<AgentState>>);

impl crate::aggregator::Enrollment for LinkEnrollment {
    fn view(&self) -> Option<crate::aggregator::View> {
        let st = self.0.lock().expect("agent state");
        if !st.enrolled() || st.removed() {
            return None;
        }
        Some(crate::aggregator::View {
            hub: st.hub.clone(),
            account: st.account.clone(),
            me: st.machine.clone(),
            chain: st.chain.clone()?,
        })
    }
}

#[cfg(test)]
mod tests;
