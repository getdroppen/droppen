//! `ChainState` definition, v3 rule constants and state-transition verification
//! (`genesis`, `verify`, `apply`, `merge`).

use std::collections::{BTreeMap, BTreeSet};

use crate::codec::check_u64;
use crate::keys::{ed25519_key, x25519_valid};

use super::codec::{ascending, valid_id};
use super::query::keys_of;
#[cfg(doc)]
use super::user_key_commit;
use super::{
    Accept, Action, Assurance, ChainClock, ChainError, DeviceKeys, DeviceRecord, DeviceStatus, Entry, Flags, Merged, PausePhase, PauseRecord,
    RetiredKeys, Signer, SlotRecord, TrustRoot, MAX_KEY_COMMITS, MAX_PASSKEY_SLOTS, MAX_PAUSE_EDGES, MAX_PAUSE_ENTRY_LEN, MAX_PAUSE_HOSTS,
    PASSKEY_DELAY_MS, RECOVERY_DELAY_MS, VERSION, VERSION_3,
};

/// A chain verified from genesis: who is in the account right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainState {
    pub(super) account: String,
    pub(super) account_key: [u8; 32],
    pub(super) recovery_key: Option<[u8; 32]>,
    /// The device that put the current recovery key in place (the genesis
    /// device for genesis's): removing it clears the key.
    recovery_set_by: Option<String>,
    /// Committed user key epochs, by epoch: their [`user_key_commit`]s.
    pub(super) user_keys: Vec<[u8; 32]>,
    /// Committed key epochs per host.
    pub(super) machine_keys: BTreeMap<String, Vec<[u8; 32]>>,
    pub(super) entries: Vec<Entry>,
    pub(super) hashes: Vec<[u8; 32]>,
    /// Every device the chain ever named, hosts included.
    pub(super) devices: BTreeMap<String, DeviceRecord>,
    /// Every passkey slot the chain ever named.
    pub(super) slots: BTreeMap<String, SlotRecord>,
    /// Hosts whose accept policy is not the default ([`Accept::Admins`]).
    pub(super) accept: BTreeMap<String, Accept>,
    /// The first v3 entry's seq: no v2 entry may follow it.
    pub(super) v3_from: Option<u64>,
    /// A host that joined or restarted hosting in the last entry: the next
    /// entry must commit its next machine key epoch.
    pub(super) host_key_due: Option<String>,
    /// The account's renewal policy (`SetRenewalPolicy`): every renewal
    /// confirmed on the device, and the entry that last set it.
    pub(super) always_assured: bool,
    pub(super) renewal_policy_seq: Option<u64>,
    /// Every renewal pause the chain started (`RenewalPause`), by op.
    pub(super) pauses: BTreeMap<[u8; 16], PauseRecord>,
}

/// Who signed an entry, as [`ChainState::apply`] established.
enum Authority {
    Recovery,
    Device(String),
    Passkey(String),
}

/// The reasons of [`ChainError::NotAllowed`] that chain v3 added, by rule:
/// the interop vectors name them, so both halves refuse for the same rule.
pub mod rules {
    /// D1 (review of chain v3): a device that runs AI does not manage the
    /// account — its agent never attests nor signs, so an admin host would
    /// make every view stale and count as an admin nobody can act as.
    /// Deferred until hosts can attest and sign (the Tauri app).
    pub const HOST_NOT_ADMIN: &str = "a device that runs AI cannot manage the account";
    /// D1 extended (re-review): nor does one that ran AI and stopped — its
    /// agent kept its signing key in a file all along.
    pub const RAN_AI_NOT_ADMIN: &str = "a device that has run AI cannot manage the account";
    pub const SELF_ADMIN: &str = "a device cannot make itself an admin";
    pub const SELF_HOST: &str = "a device cannot make itself a host";
    pub const NO_CHANGE: &str = "the device already is what this entry says";
    pub const HOST_KEY_NEXT: &str = "a new host's machine key epoch must come next";
    pub const ONLY_ADMIN_SIGNS: &str = "only an admin device may sign";
    pub const RECOVERED_ADMIN: &str = "a recovered device is an admin device";
    pub const PASSKEY_PLAIN: &str = "a passkey adds only a device that neither runs AI nor manages the account";
    pub const SLOT_GRANTS: &str = "a passkey slot grants nothing: its devices neither run AI nor manage the account";
    pub const V2_AFTER_V3: &str = "a v2 entry after the chain moved to v3";
    pub const ACCEPT_SELF: &str = "a host does not control itself";
    pub const ACCEPT_SAME: &str = "the host already accepts exactly that";
    pub const ACCEPT_NOT_HOST: &str = "only a host accepts control";
    /// `RotateHostKey` (`docs/host-identity-rotation.md` §3.4, rule 2): only
    /// a current, active host renews its identity key.
    pub const ROTATE_NOT_HOST: &str = "only a current device that runs AI renews its identity key";
    /// Rule 3: neither new key is one any device of the chain holds or held
    /// (which also keeps a host's identity off another device's key).
    pub const ROTATE_KEY_REUSED: &str = "a renewed identity key must be one the chain never named";
    /// Rule 4: the proof names an entry before this one, by its hash.
    pub const ROTATE_STAGED: &str = "the renewal was proved against another chain";
    /// Rule 5: the host's current key and its new key both signed the proof.
    pub const ROTATE_PROOF: &str = "the renewal is not signed by both the old and the new identity key";
    /// A key a renewal retired never names a device again — no device added,
    /// enrolled or joining with it, and no pending device holding it approved
    /// or activated — so whoever kept a copy of it cannot bring it back under
    /// a new id. (A key a current device holds is not refused: chains from
    /// before may name one twice.)
    pub const KEY_RETIRED: &str = "a retired identity key never comes back";
    /// `SetRenewalPolicy` (§3.4 rule 9): while the account's policy is on,
    /// a renewal not confirmed on the device (`assurance = 0`) is refused.
    pub const ROTATE_NEEDS_ASSURANCE: &str = "the account asks for every renewal to be confirmed on the device";
    /// `RenewalPause` (§3.4 rule 10): a start names an op the chain never used.
    pub const PAUSE_OP_REUSED: &str = "a renewal pause starts under an op the chain never used";
    /// A start names current hosts, at least one and at most
    /// [`super::MAX_PAUSE_HOSTS`], each once, in byte order (one list, one
    /// encoding).
    pub const PAUSE_HOSTS: &str = "a renewal pause names current hosts, at least one, each once, in byte order";
    /// A start removes at most [`super::MAX_PAUSE_EDGES`] edges in all.
    pub const PAUSE_EDGES: &str = "a renewal pause removes too many edges";
    /// A start, encoded with its signature, takes at most
    /// [`super::MAX_PAUSE_ENTRY_LEN`] bytes, so every transport carries it.
    pub const PAUSE_TOO_LARGE: &str = "a renewal pause is too large for every transport to carry";
    /// From each host, a start removes devices the chain named, at least one,
    /// each once, in byte order — never the host itself, nor a current admin
    /// (D1: an admin's control does not go by any list; pausing it is not
    /// needed, and would escape the exposure check).
    pub const PAUSE_IDS: &str =
        "a renewal pause removes, from each host, devices the chain named, at least one, each once, in byte order, never the host itself nor an admin";
    /// A completion or cancellation ends an open pause, once.
    pub const PAUSE_NOT_OPEN: &str = "only an open renewal pause ends, and only once";
    /// A completion or cancellation names no removals.
    pub const PAUSE_END_REMOVALS: &str = "a renewal pause ends without naming removals";
}

/// Which removal voids the recovery key: v2's `RemoveDevice` (unchanged, so
/// v2 chains replay as they always did) or v3's `RemoveDevice3`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecoveryRule {
    V2,
    V3,
}

fn not_allowed(seq: u64, reason: &'static str) -> ChainError {
    ChainError::NotAllowed { seq, reason }
}

impl ChainState {
    /// Start from a genesis entry (`Genesis` or `Genesis3`). `pinned_fingerprint`
    /// is the account-key fingerprint an agent was enrolled with
    /// ([`crate::identity::fingerprint`]).
    pub fn genesis(entry: &Entry, pinned_fingerprint: Option<&[u8; 16]>) -> Result<Self, ChainError> {
        let d = &entry.draft;
        let (account_key, keys, flags, recovery_key) = match &d.action {
            Action::Genesis {
                account_key,
                device,
                recovery_key,
            } => (
                account_key,
                DeviceKeys {
                    id: device.id.clone(),
                    sign_key: device.sign_key,
                    dh_key: device.dh_key,
                },
                Flags {
                    host: false,
                    admin: device.full,
                },
                recovery_key,
            ),
            Action::Genesis3 {
                account_key,
                device,
                recovery_key,
            } => (
                account_key,
                DeviceKeys {
                    id: device.id.clone(),
                    sign_key: device.sign_key,
                    dh_key: device.dh_key,
                },
                device.flags,
                recovery_key,
            ),
            _ => return Err(ChainError::NotGenesis),
        };
        if d.action.fixed_version() != Some(d.version) {
            return Err(ChainError::Version(d.version));
        }
        if d.seq != 0 {
            return Err(ChainError::OutOfOrder { expected: 0, got: d.seq });
        }
        if d.prev != [0; 32] {
            return Err(ChainError::BrokenLink { seq: 0 });
        }
        if !valid_id(&d.account) {
            return Err(ChainError::BadId { seq: 0 });
        }
        if d.signer != Signer::Account {
            return Err(not_allowed(0, "genesis must be signed by the account key"));
        }
        if let Some(pin) = pinned_fingerprint {
            if crate::identity::fingerprint(account_key) != *pin {
                return Err(ChainError::PinMismatch);
            }
        }
        if ed25519_key(account_key).is_none() || recovery_key.is_some_and(|k| ed25519_key(&k.key).is_none()) {
            return Err(ChainError::WeakKey { seq: 0 });
        }
        if recovery_key.is_some_and(|k| !k.verify(&d.account, account_key)) {
            return Err(not_allowed(0, "the recovery key's proof does not hold"));
        }
        if !entry.verify_with(account_key) {
            return Err(ChainError::BadSignature { seq: 0 });
        }
        if !flags.admin {
            return Err(not_allowed(
                0,
                if d.version == VERSION {
                    "the first device must be a full device"
                } else {
                    "the first device must be an admin device"
                },
            ));
        }
        if flags.host && flags.admin {
            return Err(not_allowed(0, rules::HOST_NOT_ADMIN));
        }
        let mut state = Self {
            account: d.account.clone(),
            account_key: *account_key,
            recovery_key: recovery_key.map(|k| k.key),
            recovery_set_by: recovery_key.map(|_| keys.id.clone()),
            user_keys: Vec::new(),
            machine_keys: BTreeMap::new(),
            entries: vec![entry.clone()],
            hashes: vec![entry.hash()],
            devices: BTreeMap::new(),
            slots: BTreeMap::new(),
            accept: BTreeMap::new(),
            v3_from: (d.version == VERSION_3).then_some(0),
            host_key_due: flags.host.then(|| keys.id.clone()),
            always_assured: false,
            renewal_policy_seq: None,
            pauses: BTreeMap::new(),
        };
        state.check_new(0, &keys)?;
        state.devices.insert(
            keys.id.clone(),
            DeviceRecord {
                info: keys,
                host: flags.host,
                admin: flags.admin,
                ran_ai: flags.host,
                status: DeviceStatus::Active,
                via_recovery: false,
                via_recovery_key: None,
                via_passkey: None,
                added_seq: 0,
                activated_seq: Some(0),
                retired: Vec::new(),
                rotated_seq: None,
            },
        );
        Ok(state)
    }

    /// Verify a whole chain from genesis.
    pub fn verify(entries: &[Entry], pinned_fingerprint: Option<&[u8; 16]>, clock: &mut ChainClock) -> Result<Self, ChainError> {
        let (first, rest) = entries.split_first().ok_or(ChainError::NotGenesis)?;
        let mut state = Self::genesis(first, pinned_fingerprint)?;
        for entry in rest {
            state.apply(entry, clock)?;
        }
        Ok(state)
    }

    /// Verify a whole chain against an enrolled agent's [`TrustRoot`]: the
    /// account key's fingerprint, and the genesis hash once it is pinned.
    pub fn verify_rooted(entries: &[Entry], root: &TrustRoot, clock: &mut ChainClock) -> Result<Self, ChainError> {
        let first = entries.first().ok_or(ChainError::NotGenesis)?;
        if root.genesis_hash.is_some_and(|pinned| pinned != first.hash()) {
            return Err(ChainError::GenesisMismatch);
        }
        Self::verify(entries, Some(&root.account_fingerprint), clock)
    }

    /// Who may sign `entry`, checked (signature included); `v2` entries see
    /// the v2 view of the state (a machine is no signer).
    fn authority(&self, entry: &Entry) -> Result<Authority, ChainError> {
        let d = &entry.draft;
        let seq = d.seq;
        let recovery_action = matches!(
            d.action,
            Action::RecoveryJoin(_) | Action::RecoveryJoin3(_) | Action::ActivateRecovered(_)
        );
        match (&d.signer, &d.action) {
            (_, Action::Genesis { .. } | Action::Genesis3 { .. }) => Err(ChainError::LateGenesis { seq }),
            (Signer::Account, _) => Err(not_allowed(seq, "the account key signs genesis and nothing else")),
            (Signer::Recovery, _) if recovery_action => {
                let key = self.recovery_key.ok_or(not_allowed(seq, "this account has no recovery key"))?;
                if !entry.verify_with(&key) {
                    return Err(ChainError::BadSignature { seq });
                }
                Ok(Authority::Recovery)
            }
            (Signer::Recovery, _) => Err(not_allowed(seq, "the recovery key signs only recovery entries")),
            (Signer::Passkey(slot), Action::AddDevice3(_) | Action::PasskeyActivate(_)) => {
                let record = self.slot(slot).ok_or_else(|| ChainError::UnknownSlot { seq, slot: slot.clone() })?;
                if !entry.verify_with(&record.slot.key) {
                    return Err(ChainError::BadSignature { seq });
                }
                Ok(Authority::Passkey(slot.clone()))
            }
            (Signer::Passkey(_), _) => Err(not_allowed(seq, "a passkey slot signs only its own joins and activations")),
            (Signer::Device(_), _) if recovery_action => Err(not_allowed(seq, "recovery entries are signed by the recovery key")),
            (Signer::Device(_), Action::PasskeyActivate(_)) => Err(not_allowed(seq, "a passkey activation is signed by its slot")),
            (Signer::Device(id), _) => {
                let v2 = d.version == VERSION;
                let signer = self
                    .devices
                    .get(id)
                    // v2 knew no signing machines: a host is no v2 signer.
                    .filter(|r| r.is_active() && !(v2 && r.host))
                    .ok_or_else(|| ChainError::UnknownId { seq, id: id.clone() })?;
                if !signer.admin {
                    return Err(not_allowed(seq, if v2 { "only a full device may sign" } else { rules::ONLY_ADMIN_SIGNS }));
                }
                if !entry.verify_with(&signer.info.sign_key) {
                    return Err(ChainError::BadSignature { seq });
                }
                Ok(Authority::Device(id.clone()))
            }
        }
    }

    /// Apply the next entry, or refuse it and leave the state as it was. An
    /// accepted entry is recorded in `clock` as first seen now, so the
    /// recovery and passkey delays always run from the moment *this* verifier
    /// applied the join.
    pub fn apply(&mut self, entry: &Entry, clock: &mut ChainClock) -> Result<(), ChainError> {
        let d = &entry.draft;
        let seq = d.seq;
        let expected = self.hashes.len() as u64;
        if seq != expected {
            return Err(ChainError::OutOfOrder { expected, got: seq });
        }
        check_u64(d.created_ms)?;
        if d.account != self.account {
            return Err(ChainError::WrongAccount { seq });
        }
        if d.prev != self.head() {
            return Err(ChainError::BrokenLink { seq });
        }
        match d.action.fixed_version() {
            Some(v) if v != d.version => return Err(ChainError::Version(d.version)),
            None if d.version != VERSION && d.version != VERSION_3 => return Err(ChainError::Version(d.version)),
            _ => {}
        }
        if matches!(d.signer, Signer::Passkey(_)) && d.version != VERSION_3 {
            return Err(ChainError::Version(d.version));
        }
        if d.version == VERSION && self.v3_from.is_some() {
            return Err(not_allowed(seq, rules::V2_AFTER_V3));
        }
        // A host that just joined (or restarted hosting) gets its next machine
        // key epoch in the very next entry, before anything else.
        if let Some(host) = &self.host_key_due {
            let covered = matches!(&d.action, Action::KeyEpochs(k) if k.machines.iter().any(|(m, _)| m == host));
            if !covered {
                return Err(not_allowed(seq, rules::HOST_KEY_NEXT));
            }
        }
        let authority = self.authority(entry)?;
        let signer_id = match &authority {
            Authority::Device(id) => Some(id.as_str()),
            _ => None,
        };
        // What the action may do. Every check happens before any change.
        let mut host_key_due = None;
        match &d.action {
            Action::Genesis { .. } | Action::Genesis3 { .. } => unreachable!("refused above"),
            Action::AddDevice(device) => {
                let keys = keys_of(&device.id, &device.sign_key, &device.dh_key);
                self.check_new(seq, &keys)?;
                self.insert(
                    keys,
                    Flags {
                        host: false,
                        admin: device.full,
                    },
                    DeviceStatus::Active,
                    seq,
                );
            }
            Action::AddMachine(machine) => {
                let keys = keys_of(&machine.id, &machine.sign_key, &machine.dh_key);
                self.check_new(seq, &keys)?;
                self.insert(keys, Flags { host: true, admin: false }, DeviceStatus::Active, seq);
            }
            Action::RecoveryJoin(device) => {
                let keys = keys_of(&device.id, &device.sign_key, &device.dh_key);
                self.check_new(seq, &keys)?;
                if !device.full {
                    return Err(not_allowed(seq, "a recovered device is a full device"));
                }
                self.insert(keys, Flags { host: false, admin: true }, DeviceStatus::Pending { join_seq: seq }, seq);
                let record = self.devices.get_mut(&device.id).expect("inserted");
                record.via_recovery = true;
                record.via_recovery_key = self.recovery_key;
            }
            Action::RecoveryJoin3(device) => {
                let keys = keys_of(&device.id, &device.sign_key, &device.dh_key);
                self.check_new(seq, &keys)?;
                if !device.flags.admin {
                    return Err(not_allowed(seq, rules::RECOVERED_ADMIN));
                }
                if device.flags.host {
                    return Err(not_allowed(seq, rules::HOST_NOT_ADMIN));
                }
                self.insert(keys, device.flags, DeviceStatus::Pending { join_seq: seq }, seq);
                let record = self.devices.get_mut(&device.id).expect("inserted");
                record.via_recovery = true;
                record.via_recovery_key = self.recovery_key;
            }
            Action::AddDevice3(device) => {
                let keys = keys_of(&device.id, &device.sign_key, &device.dh_key);
                self.check_new(seq, &keys)?;
                match &authority {
                    Authority::Passkey(slot) => {
                        if device.flags != Flags::NONE {
                            return Err(not_allowed(seq, rules::PASSKEY_PLAIN));
                        }
                        // One pending join per slot: a newer one replaces it.
                        for record in self.devices.values_mut() {
                            if record.via_passkey.as_deref() == Some(slot.as_str()) && matches!(record.status, DeviceStatus::Pending { .. }) {
                                record.status = DeviceStatus::Removed;
                            }
                        }
                        self.insert(keys, Flags::NONE, DeviceStatus::Pending { join_seq: seq }, seq);
                        self.devices.get_mut(&device.id).expect("inserted").via_passkey = Some(slot.clone());
                    }
                    _ => {
                        if device.flags.host && device.flags.admin {
                            return Err(not_allowed(seq, rules::HOST_NOT_ADMIN));
                        }
                        if device.flags.host {
                            host_key_due = Some(device.id.clone());
                        }
                        self.insert(keys, device.flags, DeviceStatus::Active, seq);
                    }
                }
            }
            Action::ApproveDevice(id) => {
                let record = self.devices.get(id).ok_or_else(|| ChainError::UnknownId { seq, id: id.clone() })?;
                if !matches!(record.status, DeviceStatus::Pending { .. }) {
                    return Err(not_allowed(seq, "only a pending device can be approved"));
                }
                self.check_not_retired(seq, &record.info)?;
                let record = self.devices.get_mut(id).expect("present");
                record.status = DeviceStatus::Active;
                record.activated_seq = Some(seq);
            }
            Action::ActivateRecovered(id) => {
                let record = self.devices.get(id).ok_or_else(|| ChainError::UnknownId { seq, id: id.clone() })?;
                let DeviceStatus::Pending { join_seq } = record.status else {
                    return Err(not_allowed(seq, "only a pending device can be activated"));
                };
                self.check_not_retired(seq, &record.info)?;
                if !record.via_recovery {
                    return Err(not_allowed(
                        seq,
                        "only a device that came back with the recovery words activates with them",
                    ));
                }
                if let Some(ready_ms) = clock.ready_at(join_seq, seq, RECOVERY_DELAY_MS) {
                    return Err(ChainError::TooEarly { seq, ready_ms });
                }
                let record = self.devices.get_mut(id).expect("present");
                record.status = DeviceStatus::Active;
                record.activated_seq = Some(seq);
            }
            Action::PasskeyActivate(id) => {
                let Authority::Passkey(slot) = &authority else {
                    unreachable!("only a slot signs an activation")
                };
                let record = self.devices.get(id).ok_or_else(|| ChainError::UnknownId { seq, id: id.clone() })?;
                let DeviceStatus::Pending { join_seq } = record.status else {
                    return Err(not_allowed(seq, "only a pending device can be activated"));
                };
                self.check_not_retired(seq, &record.info)?;
                if record.via_passkey.as_deref() != Some(slot.as_str()) {
                    return Err(not_allowed(seq, "a passkey slot activates only the device it added"));
                }
                if !self.slot(slot).is_some_and(|s| s.slot.self_activate) {
                    return Err(not_allowed(seq, "this passkey slot does not let its devices activate themselves"));
                }
                if let Some(ready_ms) = clock.ready_at(join_seq, seq, PASSKEY_DELAY_MS) {
                    return Err(ChainError::TooEarly { seq, ready_ms });
                }
                let record = self.devices.get_mut(id).expect("present");
                record.status = DeviceStatus::Active;
                record.activated_seq = Some(seq);
            }
            Action::RemoveDevice(id) => {
                // v2: a device (never a machine).
                let record = self
                    .devices
                    .get(id)
                    .filter(|r| r.status != DeviceStatus::Removed && !r.host)
                    .ok_or_else(|| ChainError::UnknownId { seq, id: id.clone() })?;
                if record.is_current_admin() && self.admins_except(id) == 0 {
                    return Err(ChainError::LastFullDevice { seq });
                }
                self.remove(id, RecoveryRule::V2);
            }
            Action::RemoveMachine(id) => {
                // v2: a current machine.
                self.devices
                    .get(id)
                    .filter(|r| r.is_current_host())
                    .ok_or_else(|| ChainError::UnknownId { seq, id: id.clone() })?;
                self.devices.get_mut(id).expect("present").status = DeviceStatus::Removed;
            }
            Action::RemoveDevice3(id) => {
                let record = self
                    .devices
                    .get(id)
                    .filter(|r| r.status != DeviceStatus::Removed)
                    .ok_or_else(|| ChainError::UnknownId { seq, id: id.clone() })?;
                if record.is_current_admin() && self.admins_except(id) == 0 {
                    return Err(ChainError::LastAdmin { seq });
                }
                self.remove(id, RecoveryRule::V3);
            }
            Action::SetAdmin { id, admin } => {
                let record = self
                    .devices
                    .get(id)
                    .filter(|r| r.is_active())
                    .ok_or_else(|| ChainError::UnknownId { seq, id: id.clone() })?;
                if *admin && signer_id == Some(id.as_str()) {
                    return Err(not_allowed(seq, rules::SELF_ADMIN));
                }
                if record.admin == *admin {
                    return Err(not_allowed(seq, rules::NO_CHANGE));
                }
                if *admin && record.host {
                    return Err(not_allowed(seq, rules::HOST_NOT_ADMIN));
                }
                if *admin && (record.ran_ai || self.machine_key_epochs(id) > 0) {
                    return Err(not_allowed(seq, rules::RAN_AI_NOT_ADMIN));
                }
                if !*admin && self.admins_except(id) == 0 {
                    return Err(ChainError::LastAdmin { seq });
                }
                // A demoted admin that knows the *current* recovery words —
                // it set them, or came back with them — keeps that knowledge:
                // as with its removal, the key stops counting (every new user
                // key is sealed for it, and any device reads those packages)
                // until an admin sets a new one. Words set after it came back
                // with older ones stand.
                let knows_rk = self.knows_current_recovery_key(id);
                self.devices.get_mut(id).expect("present").admin = *admin;
                // A demoted admin computed the PRF of the slots it registered:
                // they go with its admin standing (as with its removal).
                if !*admin {
                    for slot in self.slots.values_mut() {
                        if !slot.removed && slot.set_by == *id {
                            slot.removed = true;
                        }
                    }
                    if knows_rk {
                        self.recovery_key = None;
                        self.recovery_set_by = None;
                    }
                }
            }
            Action::SetHost { id, host } => {
                let record = self
                    .devices
                    .get(id)
                    .filter(|r| r.is_active())
                    .ok_or_else(|| ChainError::UnknownId { seq, id: id.clone() })?;
                if *host && signer_id == Some(id.as_str()) {
                    return Err(not_allowed(seq, rules::SELF_HOST));
                }
                if record.host == *host {
                    return Err(not_allowed(seq, rules::NO_CHANGE));
                }
                if *host && record.admin {
                    return Err(not_allowed(seq, rules::HOST_NOT_ADMIN));
                }
                if *host {
                    host_key_due = Some(id.clone());
                } else {
                    // Its accept policy goes with its hosting: restarting
                    // starts from admins only, never silently from before.
                    self.accept.remove(id);
                }
                let record = self.devices.get_mut(id).expect("present");
                record.host = *host;
                record.ran_ai |= *host;
            }
            Action::SetRecoveryKey(key) => {
                if key.is_some_and(|k| ed25519_key(&k.key).is_none()) {
                    return Err(ChainError::WeakKey { seq });
                }
                if key.is_some_and(|k| !k.verify(&self.account, &self.account_key)) {
                    return Err(not_allowed(seq, "the recovery key's proof does not hold"));
                }
                self.recovery_key = key.map(|k| k.key);
                self.recovery_set_by = match (signer_id, key) {
                    (Some(id), Some(_)) => Some(id.to_string()),
                    _ => None,
                };
            }
            Action::KeyEpochs(k) => {
                if k.user.is_none() && k.machines.is_empty() {
                    return Err(not_allowed(seq, "a key epoch entry moves no key"));
                }
                if k.machines.len() > MAX_KEY_COMMITS {
                    return Err(not_allowed(seq, "too many machine keys in one entry"));
                }
                if k.user.is_some_and(|c| c.epoch as usize != self.user_keys.len()) {
                    return Err(not_allowed(seq, "a user key epoch must be the one after the last"));
                }
                let mut seen = BTreeSet::new();
                for (machine, c) in &k.machines {
                    if self.machine(machine).is_none() {
                        return Err(ChainError::UnknownId { seq, id: machine.clone() });
                    }
                    if !seen.insert(machine.as_str()) {
                        return Err(not_allowed(seq, "a machine twice in one entry"));
                    }
                    let next = self.machine_keys.get(machine).map_or(0, Vec::len);
                    if c.epoch as usize != next {
                        return Err(not_allowed(seq, "a machine key epoch must be the one after the last"));
                    }
                }
                if let Some(c) = k.user {
                    self.user_keys.push(c.hash);
                }
                for (machine, c) in &k.machines {
                    self.machine_keys.entry(machine.clone()).or_default().push(c.hash);
                }
            }
            Action::PasskeySlotSet(slot) => {
                if !valid_id(&slot.slot) {
                    return Err(ChainError::BadId { seq });
                }
                if self.slots.contains_key(&slot.slot) {
                    return Err(ChainError::DuplicateId { seq, id: slot.slot.clone() });
                }
                if slot.grants != 0 {
                    return Err(not_allowed(seq, rules::SLOT_GRANTS));
                }
                if ed25519_key(&slot.key).is_none() {
                    return Err(ChainError::WeakKey { seq });
                }
                if !slot.verify(&self.account, &self.account_key) {
                    return Err(not_allowed(seq, "the passkey slot's proof does not hold"));
                }
                let current: Vec<&SlotRecord> = self.slots.values().filter(|s| !s.removed).collect();
                if current.len() >= MAX_PASSKEY_SLOTS {
                    return Err(not_allowed(seq, "too many passkey slots"));
                }
                if current.iter().any(|s| s.slot.cred_hash == slot.cred_hash) {
                    return Err(not_allowed(seq, "that passkey already has a current slot"));
                }
                self.slots.insert(
                    slot.slot.clone(),
                    SlotRecord {
                        slot: slot.clone(),
                        set_by: signer_id.expect("an admin signs a slot").to_string(),
                        added_seq: seq,
                        removed: false,
                    },
                );
            }
            Action::PasskeySlotRemove(slot) => {
                if self.slot(slot).is_none() {
                    return Err(ChainError::UnknownSlot { seq, slot: slot.clone() });
                }
                self.slots.get_mut(slot).expect("present").removed = true;
            }
            Action::SetAccept { host, from } => {
                let record = self
                    .devices
                    .get(host)
                    .filter(|r| r.is_active())
                    .ok_or_else(|| ChainError::UnknownId { seq, id: host.clone() })?;
                if !record.host {
                    return Err(not_allowed(seq, rules::ACCEPT_NOT_HOST));
                }
                if let Accept::Devices(ids) = from {
                    for id in ids {
                        if !valid_id(id) {
                            return Err(ChainError::BadId { seq });
                        }
                        if self.device(id).is_none() {
                            return Err(ChainError::UnknownId { seq, id: id.clone() });
                        }
                        if id == host {
                            return Err(not_allowed(seq, rules::ACCEPT_SELF));
                        }
                    }
                }
                if self.accept_policy(host) == *from {
                    return Err(not_allowed(seq, rules::ACCEPT_SAME));
                }
                // Machine keys follow the accept policy (review D2): a device
                // the host stops accepting may have its MK, so a narrowing
                // takes a new MK epoch for the host in the very next entry.
                let before = self.extra_controllers(host, &self.accept_policy(host));
                let after = self.extra_controllers(host, from);
                if before.iter().any(|d| !after.contains(d)) {
                    host_key_due = Some(host.clone());
                }
                match from {
                    Accept::Admins => {
                        self.accept.remove(host);
                    }
                    other => {
                        self.accept.insert(host.clone(), other.clone());
                    }
                }
            }
            Action::RotateHostKey(r) => {
                // `docs/host-identity-rotation.md` §3.4. Rule 1 (v3 only, an
                // active admin signs) and rule 7 (a host that owes a machine
                // key epoch gets that first) are checked above, as for every
                // entry.
                let old = self
                    .machine(&r.host)
                    .map(|d| (d.info.sign_key, d.info.dh_key))
                    .ok_or_else(|| not_allowed(seq, rules::ROTATE_NOT_HOST))?;
                if ed25519_key(&r.sign_key).is_none() || !x25519_valid(&r.dh_key) {
                    return Err(ChainError::WeakKey { seq });
                }
                if self.ever_named(&r.sign_key) || self.ever_named(&r.dh_key) {
                    return Err(not_allowed(seq, rules::ROTATE_KEY_REUSED));
                }
                if r.staged_seq >= seq || self.hash_at(r.staged_seq) != Some(r.staged_head) {
                    return Err(not_allowed(seq, rules::ROTATE_STAGED));
                }
                if !r.verify(&self.account, &old.0, &old.1) {
                    return Err(not_allowed(seq, rules::ROTATE_PROOF));
                }
                // Rule 9: the account's policy may ask for every renewal to
                // be confirmed on the device.
                if self.always_assured && r.assurance != Assurance::OnDevice {
                    return Err(not_allowed(seq, rules::ROTATE_NEEDS_ASSURANCE));
                }
                // Rule 6: its next machine key epoch — sealed to the new key
                // only — comes in the very next entry.
                host_key_due = Some(r.host.clone());
                let record = self.devices.get_mut(&r.host).expect("a current host");
                record.retired.push(RetiredKeys {
                    sign_key: old.0,
                    dh_key: old.1,
                    until_seq: seq,
                    by_assured: r.assurance == Assurance::OnDevice,
                });
                record.info.sign_key = r.sign_key;
                record.info.dh_key = r.dh_key;
                record.rotated_seq = Some(seq);
            }
            Action::SetRenewalPolicy { always_assured } => {
                // §3.4 rule 9. An active admin signs it (checked above, as
                // for every entry); setting what is already set is allowed.
                self.always_assured = *always_assured;
                self.renewal_policy_seq = Some(seq);
            }
            Action::RenewalPause { op, phase, removals } => {
                // §3.4 rule 10. A current, active admin signs it — a start or
                // an end, not necessarily the one that started it (checked
                // above, as for every entry; a passkey or the recovery words
                // sign nothing of it).
                let signer = signer_id.expect("an admin signs a renewal pause").to_string();
                match phase {
                    PausePhase::Start => {
                        if self.pauses.contains_key(op) {
                            return Err(not_allowed(seq, rules::PAUSE_OP_REUSED));
                        }
                        // Canonical: hosts, and each host's ids, strictly
                        // ascending by bytes — so each once, and one list has
                        // one encoding.
                        if removals.is_empty()
                            || removals.len() > MAX_PAUSE_HOSTS
                            || !ascending(removals.iter().map(|(h, _)| h))
                            || removals.iter().any(|(h, _)| self.machine(h).is_none())
                        {
                            return Err(not_allowed(seq, rules::PAUSE_HOSTS));
                        }
                        if removals.iter().map(|(_, ids)| ids.len()).sum::<usize>() > MAX_PAUSE_EDGES {
                            return Err(not_allowed(seq, rules::PAUSE_EDGES));
                        }
                        if entry.encode().len() > MAX_PAUSE_ENTRY_LEN {
                            return Err(not_allowed(seq, rules::PAUSE_TOO_LARGE));
                        }
                        for (host, ids) in removals {
                            if ids.is_empty()
                                || !ascending(ids)
                                || ids
                                    .iter()
                                    .any(|id| id == host || !self.devices.contains_key(id) || self.admin(id).is_some())
                            {
                                return Err(not_allowed(seq, rules::PAUSE_IDS));
                            }
                        }
                        self.pauses.insert(
                            *op,
                            PauseRecord {
                                removals: removals.clone(),
                                start_seq: seq,
                                signer,
                                end: None,
                            },
                        );
                    }
                    PausePhase::Completed | PausePhase::Cancelled => {
                        if !self.pauses.get(op).is_some_and(|p| p.end.is_none()) {
                            return Err(not_allowed(seq, rules::PAUSE_NOT_OPEN));
                        }
                        if !removals.is_empty() {
                            return Err(not_allowed(seq, rules::PAUSE_END_REMOVALS));
                        }
                        self.pauses.get_mut(op).expect("open").end = Some((*phase, seq));
                    }
                }
            }
        }
        self.host_key_due = host_key_due;
        if d.version == VERSION_3 && self.v3_from.is_none() {
            self.v3_from = Some(seq);
        }
        self.entries.push(entry.clone());
        self.hashes.push(entry.hash());
        clock.observe(seq);
        Ok(())
    }

    /// Mark `id` removed, with what removing it takes along: a recovery key it
    /// set or came back with (it knows `RK`), and a passkey slot it registered
    /// or joined with (it computed the slot's PRF).
    /// Whether `id` knows the account's current recovery words: it set them,
    /// or came back with them (chain v3; write gate).
    fn knows_current_recovery_key(&self, id: &str) -> bool {
        self.recovery_key.is_some()
            && (self.recovery_set_by.as_deref() == Some(id) || self.devices.get(id).and_then(|d| d.via_recovery_key) == self.recovery_key)
    }

    fn remove(&mut self, id: &str, rule: RecoveryRule) {
        let record = self.devices.get(id).expect("present").clone();
        // A device that set the recovery key, or came back with it, knows
        // `RK`: once it is removed the key is no longer the user's alone, so
        // it stops counting (architecture doc §1 "吊销与轮换") until an admin
        // sets a new one. v2 voids whatever words the account has; v3 only
        // the words the device knows — newer ones set since stand.
        let knows_rk = match rule {
            RecoveryRule::V2 => record.via_recovery || self.recovery_set_by.as_deref() == Some(id),
            RecoveryRule::V3 => self.knows_current_recovery_key(id),
        };
        if knows_rk {
            self.recovery_key = None;
            self.recovery_set_by = None;
        }
        for slot in self.slots.values_mut() {
            if !slot.removed && (slot.set_by == id || record.via_passkey.as_deref() == Some(slot.slot.slot.as_str())) {
                slot.removed = true;
            }
        }
        self.devices.get_mut(id).expect("present").status = DeviceStatus::Removed;
    }

    fn insert(&mut self, info: DeviceKeys, flags: Flags, status: DeviceStatus, seq: u64) {
        let activated_seq = (status == DeviceStatus::Active).then_some(seq);
        self.devices.insert(
            info.id.clone(),
            DeviceRecord {
                info,
                host: flags.host,
                admin: flags.admin,
                ran_ai: flags.host,
                status,
                via_recovery: false,
                via_recovery_key: None,
                via_passkey: None,
                added_seq: seq,
                activated_seq,
                retired: Vec::new(),
                rotated_seq: None,
            },
        );
    }

    /// The current devices other than admins and the host itself that
    /// policy `from` lets control `host`.
    fn extra_controllers(&self, host: &str, from: &Accept) -> BTreeSet<String> {
        self.devices
            .values()
            .filter(|d| d.is_active() && !d.admin && d.info.id != host)
            .filter(|d| match from {
                Accept::Admins => false,
                Accept::All => true,
                Accept::Devices(ids) => ids.contains(&d.info.id),
            })
            .map(|d| d.info.id.clone())
            .collect()
    }

    /// Active admins other than `id`.
    fn admins_except(&self, id: &str) -> usize {
        self.devices.values().filter(|d| d.is_current_admin() && d.info.id != id).count()
    }

    /// Apply whatever of `entries` this view lacks. Entries it already has must
    /// be the ones it has (anything else is a fork); entries beyond must follow
    /// on. Returns how many were applied.
    ///
    /// **Not atomic** ([`ChainState::merge_partial`]): on an error, the entries
    /// before the one refused stay applied. A verifier acts on everything that
    /// took effect — its seq before and after — never only on `Ok` (M2
    /// re-review: a join followed by a spoiled entry in one batch was applied,
    /// the batch "failed", and nobody was told about the join).
    pub fn merge(&mut self, entries: &[Entry], clock: &mut ChainClock) -> Result<usize, ChainError> {
        let merged = self.merge_partial(entries, clock);
        match merged.error {
            Some(error) => Err(error),
            None => Ok(merged.applied),
        }
    }

    /// [`ChainState::merge`], saying both how far it got and why it stopped.
    ///
    /// Partial on purpose rather than all-or-nothing: a recovery join followed
    /// by a self-activation this verifier's clock says is too early must leave
    /// the join applied — first seen now, alerted about, and vetoable — or the
    /// verifier would never see the join at all, and so never be able to take
    /// the activation either (the delay runs from its first sighting).
    pub fn merge_partial(&mut self, entries: &[Entry], clock: &mut ChainClock) -> Merged {
        let mut applied = 0;
        for entry in entries {
            let seq = entry.seq();
            if seq <= self.seq() {
                if self.hashes[seq as usize] != entry.hash() {
                    return Merged {
                        applied,
                        error: Some(ChainError::Fork { seq }),
                    };
                }
                continue;
            }
            if let Err(error) = self.apply(entry, clock) {
                return Merged { applied, error: Some(error) };
            }
            applied += 1;
        }
        Merged { applied, error: None }
    }

    /// A new device's id and keys: a valid id never used before, canonical
    /// keys of full order, and neither key one a renewal retired
    /// ([`rules::KEY_RETIRED`]). Every entry that names a device's keys —
    /// genesis, `AddDevice`, `AddMachine`, `RecoveryJoin`, `RecoveryJoin3`,
    /// `AddDevice3` (an admin's or a passkey's) — comes through here; an
    /// approval or activation checks the pending device's keys again
    /// ([`ChainState::check_not_retired`]).
    fn check_new(&self, seq: u64, keys: &DeviceKeys) -> Result<(), ChainError> {
        if !valid_id(&keys.id) {
            return Err(ChainError::BadId { seq });
        }
        if self.devices.contains_key(&keys.id) {
            return Err(ChainError::DuplicateId { seq, id: keys.id.clone() });
        }
        if ed25519_key(&keys.sign_key).is_none() || !x25519_valid(&keys.dh_key) {
            return Err(ChainError::WeakKey { seq });
        }
        self.check_not_retired(seq, keys)
    }

    /// Neither of `keys` is one a renewal retired ([`rules::KEY_RETIRED`]):
    /// checked when keys name a new device ([`ChainState::check_new`]) and
    /// again when a pending device becomes active (`ApproveDevice`,
    /// `ActivateRecovered`, `PasskeyActivate`) — a join made with a host's
    /// key before its renewal does not come alive after it.
    fn check_not_retired(&self, seq: u64, keys: &DeviceKeys) -> Result<(), ChainError> {
        if self.is_retired_key(&keys.sign_key) || self.is_retired_key(&keys.dh_key) {
            return Err(not_allowed(seq, rules::KEY_RETIRED));
        }
        Ok(())
    }
}
