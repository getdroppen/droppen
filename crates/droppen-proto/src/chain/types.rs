//! Protocol records, actions, error types, clock and attestation data structures
//! for the device chain.

use std::collections::BTreeMap;

use ed25519_dalek::SigningKey;
use thiserror::Error;

use crate::codec::{put_str16, DecodeError, Reader};
use crate::sig;

#[cfg(doc)]
use super::{rules, Assurance, PASSKEY_DELAY_MS, RECOVERY_DELAY_MS};
use super::{ChainState, HostRotation, KeyCommits, PasskeySlot, RecoveryKey, MAX_ID_LEN, VERSION, VERSION_3};

/// A device as a **v2** entry names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    pub id: String,
    /// Ed25519: signs chain entries and attestations.
    pub sign_key: [u8; 32],
    /// X25519: the Noise static key, and what keys are sealed to and from.
    pub dh_key: [u8; 32],
    /// v2's "full device": an admin in the v3 state. A limited one is not.
    pub full: bool,
}

/// A machine as a **v2** `AddMachine` names it: a host in the v3 state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineInfo {
    pub id: String,
    pub sign_key: [u8; 32],
    pub dh_key: [u8; 32],
}

/// A device's two flags (`DeviceV3`'s last byte: bit 0 host, bit 1 admin;
/// every other bit must be 0).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Flags {
    /// 可运行 AI: runs an agent, can be controlled, has machine keys.
    pub host: bool,
    /// 可管理账号: signs entries, holds `UK`, attests.
    pub admin: bool,
}

impl Flags {
    pub const HOST: u8 = 0b01;
    pub const ADMIN: u8 = 0b10;
    pub const NONE: Flags = Flags { host: false, admin: false };

    pub fn to_byte(self) -> u8 {
        (if self.host { Self::HOST } else { 0 }) | (if self.admin { Self::ADMIN } else { 0 })
    }

    /// Unknown bits are refused: one byte, one meaning.
    pub fn from_byte(b: u8) -> Result<Self, DecodeError> {
        if b & !(Self::HOST | Self::ADMIN) != 0 {
            return Err(DecodeError::Invalid("device flags"));
        }
        Ok(Self {
            host: b & Self::HOST != 0,
            admin: b & Self::ADMIN != 0,
        })
    }
}

/// A device as a **v3** entry names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceV3 {
    pub id: String,
    pub sign_key: [u8; 32],
    pub dh_key: [u8; 32],
    pub flags: Flags,
}

/// A device's identity in the state: its id and its two public keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceKeys {
    pub id: String,
    pub sign_key: [u8; 32],
    pub dh_key: [u8; 32],
}

/// Whom a host accepts control from (`SetAccept`), besides admin devices,
/// which it always accepts.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Accept {
    /// Admin devices only: the default.
    #[default]
    Admins,
    /// Every current device of the account.
    All,
    /// Admin devices and these (ascending, no repeats).
    Devices(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    // ---- v2 only
    Genesis {
        account_key: [u8; 32],
        device: DeviceInfo,
        recovery_key: Option<RecoveryKey>,
    },
    AddDevice(DeviceInfo),
    RemoveDevice(String),
    AddMachine(MachineInfo),
    RemoveMachine(String),
    RecoveryJoin(DeviceInfo),
    // ---- either version (the draft's version says which)
    ApproveDevice(String),
    ActivateRecovered(String),
    SetRecoveryKey(Option<RecoveryKey>),
    KeyEpochs(KeyCommits),
    // ---- v3 only
    /// Kind 6 in a v3 entry: the recovered device must be an admin, and may
    /// be a host.
    RecoveryJoin3(DeviceV3),
    Genesis3 {
        account_key: [u8; 32],
        device: DeviceV3,
        recovery_key: Option<RecoveryKey>,
    },
    AddDevice3(DeviceV3),
    SetAdmin {
        id: String,
        admin: bool,
    },
    SetHost {
        id: String,
        host: bool,
    },
    RemoveDevice3(String),
    PasskeySlotSet(PasskeySlot),
    PasskeySlotRemove(String),
    PasskeyActivate(String),
    SetAccept {
        host: String,
        from: Accept,
    },
    /// Kind 20: a current host renews its identity key
    /// (`docs/host-identity-rotation.md` §3.4).
    RotateHostKey(HostRotation),
    /// Kind 21: the account's renewal policy (§3.4 rule 9): while
    /// `always_assured` is on, every renewal must be confirmed on the device
    /// (`assurance = 1`). Byte 0 or 1.
    SetRenewalPolicy {
        always_assured: bool,
    },
    /// Kind 22: control paused over hosts while identity keys are renewed
    /// (§3.4 rule 10) — an overlay, not an edit: a start names, per host, the
    /// devices it stops accepting for now; while the pause is open, the
    /// host's effective accept is its `SetAccept` base minus those
    /// ([`ChainState::may_control`], so [`ChainState::authorize_control`];
    /// [`ChainState::paused_edges`]); a completion or cancellation lifts it.
    /// A `SetAccept` only ever changes the base. The whole entry fits every
    /// transport ([`MAX_PAUSE_ENTRY_LEN`]).
    RenewalPause {
        op: [u8; 16],
        phase: PausePhase,
        /// Start: each host and the ids it stops accepting (never a current
        /// admin), hosts and each host's ids in byte order. End: empty.
        removals: Vec<(String, Vec<String>)>,
    },
}

/// What a [`Action::RenewalPause`] marker says (its byte; any other does not
/// decode).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PausePhase {
    /// 0: control between the hosts is paused for their renewals.
    Start,
    /// 1: their renewals are done and the control restored.
    Completed,
    /// 2: the pause is given up.
    Cancelled,
}

impl PausePhase {
    pub fn to_byte(self) -> u8 {
        match self {
            PausePhase::Start => 0,
            PausePhase::Completed => 1,
            PausePhase::Cancelled => 2,
        }
    }

    pub fn from_byte(b: u8) -> Result<Self, DecodeError> {
        match b {
            0 => Ok(PausePhase::Start),
            1 => Ok(PausePhase::Completed),
            2 => Ok(PausePhase::Cancelled),
            _ => Err(DecodeError::Invalid("renewal pause phase")),
        }
    }
}

/// The most hosts one renewal pause may name.
pub const MAX_PAUSE_HOSTS: usize = 256;
/// The most edges (host, id) one renewal pause may remove.
pub const MAX_PAUSE_EDGES: usize = 1024;
/// The most bytes a renewal pause entry may take, encoded with its signature
/// (§3.4 rule 10, 大小上限): what every transport that carries chain entries
/// holds. [`crate::handshake::MAX_HELLO_ENTRIES`] of them, each behind its
/// u16 length, fit a hello beside the most client info and a reply beside the
/// most server info ([`crate::noise::MAX_HELLO_PAYLOAD`]); one fits a `CHAIN`
/// frame ([`crate::frame::MAX_PAYLOAD_LEN`]). A larger one is refused
/// ([`rules::PAUSE_TOO_LARGE`]): a cycle that needs more is split into
/// several pauses. The TS verifier holds the same number.
pub const MAX_PAUSE_ENTRY_LEN: usize = 4000;

/// A renewal pause as the chain has it, by op.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PauseRecord {
    /// Each host and the ids it stops accepting while the pause is open.
    pub removals: Vec<(String, Vec<String>)>,
    pub start_seq: u64,
    /// The admin that started it (it stays in force if that admin is later
    /// demoted or removed).
    pub signer: String,
    /// How and where it ended (completed or cancelled), once it did.
    pub end: Option<(PausePhase, u64)>,
}

/// A renewal pause still open ([`ChainState::open_pauses`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenPause {
    pub op: [u8; 16],
    pub start_seq: u64,
    pub signer: String,
    pub removals: Vec<(String, Vec<String>)>,
}

impl Action {
    pub fn kind(&self) -> u8 {
        match self {
            Action::Genesis { .. } => 1,
            Action::AddDevice(_) => 2,
            Action::RemoveDevice(_) => 3,
            Action::AddMachine(_) => 4,
            Action::RemoveMachine(_) => 5,
            Action::RecoveryJoin(_) | Action::RecoveryJoin3(_) => 6,
            Action::ApproveDevice(_) => 7,
            Action::ActivateRecovered(_) => 8,
            Action::SetRecoveryKey(_) => 9,
            Action::KeyEpochs(_) => 10,
            Action::Genesis3 { .. } => 11,
            Action::AddDevice3(_) => 12,
            Action::SetAdmin { .. } => 13,
            Action::SetHost { .. } => 14,
            Action::RemoveDevice3(_) => 15,
            Action::PasskeySlotSet(_) => 16,
            Action::PasskeySlotRemove(_) => 17,
            Action::PasskeyActivate(_) => 18,
            Action::SetAccept { .. } => 19,
            Action::RotateHostKey(_) => 20,
            Action::SetRenewalPolicy { .. } => 21,
            Action::RenewalPause { .. } => 22,
        }
    }

    /// The one version this action exists in, or `None` for the four that
    /// both versions share (the draft's version byte decides those).
    pub fn fixed_version(&self) -> Option<u8> {
        match self {
            Action::Genesis { .. }
            | Action::AddDevice(_)
            | Action::RemoveDevice(_)
            | Action::AddMachine(_)
            | Action::RemoveMachine(_)
            | Action::RecoveryJoin(_) => Some(VERSION),
            Action::ApproveDevice(_) | Action::ActivateRecovered(_) | Action::SetRecoveryKey(_) | Action::KeyEpochs(_) => None,
            _ => Some(VERSION_3),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Signer {
    /// The account key `AK`: genesis only.
    Account,
    /// A device, by id.
    Device(String),
    /// The recovery key `RSK`: recovery-join and activate-recovered only.
    Recovery,
    /// A passkey slot's `PAK` (v3): its own pending join and activation only.
    Passkey(String),
}

/// An entry before it is signed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    /// [`VERSION`] (2) or [`VERSION_3`]; covered by the signature.
    pub version: u8,
    pub account: String,
    pub seq: u64,
    pub prev: [u8; 32],
    pub created_ms: u64,
    pub signer: Signer,
    pub action: Action,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub draft: Draft,
    pub signature: [u8; 64],
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ChainError {
    #[error(transparent)]
    Decode(#[from] DecodeError),
    #[error("unsupported chain entry version {0}")]
    Version(u8),
    #[error("entry {seq}: bad signature")]
    BadSignature { seq: u64 },
    #[error("entry {seq}: belongs to another account")]
    WrongAccount { seq: u64 },
    #[error("expected entry {expected}, got {got}")]
    OutOfOrder { expected: u64, got: u64 },
    #[error("entry {seq}: does not follow the entry before it")]
    BrokenLink { seq: u64 },
    #[error("the first entry is not a genesis")]
    NotGenesis,
    #[error("entry {seq}: a genesis after the first entry")]
    LateGenesis { seq: u64 },
    #[error("the account key does not match the pinned fingerprint")]
    PinMismatch,
    #[error("the genesis entry is not the one pinned at enrollment")]
    GenesisMismatch,
    #[error("entry {seq}: {reason}")]
    NotAllowed { seq: u64, reason: &'static str },
    #[error("entry {seq}: id {id:?} was already used")]
    DuplicateId { seq: u64, id: String },
    #[error("entry {seq}: no current device or machine {id:?}")]
    UnknownId { seq: u64, id: String },
    #[error("entry {seq}: would remove the last full device")]
    LastFullDevice { seq: u64 },
    #[error("entry {seq}: would leave the account without an admin device")]
    LastAdmin { seq: u64 },
    #[error("entry {seq}: no current passkey slot {slot:?}")]
    UnknownSlot { seq: u64, slot: String },
    #[error("entry {seq}: invalid or small-order key")]
    WeakKey { seq: u64 },
    #[error("entry {seq}: invalid id")]
    BadId { seq: u64 },
    #[error("entry {seq}: a pending device may activate itself only from {ready_ms} on")]
    TooEarly { seq: u64, ready_ms: u64 },
    #[error("the chain was rolled back: seen up to {seen}, offered up to {offered}")]
    Rollback { seen: u64, offered: u64 },
    #[error("the chain forked at entry {seq}")]
    Fork { seq: u64 },
    #[error("the other side has seen the chain up to {seq}, beyond this view")]
    Behind { seq: u64 },
    #[error("device {0:?} is not a current, active device of this account, or its key does not match")]
    UnknownDevice(String),
    #[error("bad attestation: {0}")]
    BadAttestation(&'static str),
    #[error("no key epoch {epoch} is committed for {id:?}")]
    UncommittedKey { id: String, epoch: u32 },
    #[error("the key for {id:?} epoch {epoch} is not the one the chain committed")]
    KeyMismatch { id: String, epoch: u32 },
    #[error("device {device:?} may not control {host:?}: {reason}")]
    NotAccepted { device: String, host: String, reason: &'static str },
    #[error("a device does not control itself")]
    SelfControl,
}

/// What [`ChainState::merge_partial`] did with a batch.
#[derive(Debug, PartialEq, Eq)]
pub struct Merged {
    /// How many entries it applied: the longest run, past what the view had,
    /// that verifies. These stay applied whatever `error` says.
    pub applied: usize,
    /// Why it stopped before the end of the batch, if it did.
    pub error: Option<ChainError>,
}

/// The highest point of a chain a verifier has seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Checkpoint {
    pub seq: u64,
    pub head: [u8; 32],
}

/// What an agent trusts an account by, fixed when it was enrolled: the account
/// key's fingerprint from the code the user typed, and — once a chain has
/// verified against that — the hash of the genesis entry itself.
///
/// `AK` signs only genesis and is destroyed after it, so a second genesis under
/// the same key should never exist. Pinning the hash as well means that even if
/// `AK` had leaked (a device that failed to destroy it, say), a different
/// genesis could not later be passed off on an enrolled agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrustRoot {
    pub account_fingerprint: [u8; 16],
    /// `None` only between reading the code and first verifying a chain.
    pub genesis_hash: Option<[u8; 32]>,
}

impl TrustRoot {
    /// The root for an enrollment code's fingerprint, before any chain was seen.
    pub fn from_fingerprint(account_fingerprint: [u8; 16]) -> Self {
        Self {
            account_fingerprint,
            genesis_hash: None,
        }
    }

    /// Pin the genesis of a chain verified against this root.
    pub fn pinned_to(self, chain: &ChainState) -> Self {
        Self {
            genesis_hash: Some(chain.genesis_hash()),
            ..self
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceStatus {
    Active,
    /// Joined at `join_seq` with the recovery key or a passkey slot; not yet
    /// approved or activated.
    Pending {
        join_seq: u64,
    },
    Removed,
}

/// A device as the chain has it now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceRecord {
    pub info: DeviceKeys,
    /// Runs an agent and has machine keys (v2: a machine).
    pub host: bool,
    /// Manages the account (v2: a full device).
    pub admin: bool,
    /// Has run AI here at some point — been a host, so its agent held its
    /// key in a file (review of chain v3: such a device never becomes an
    /// admin, [`rules::RAN_AI_NOT_ADMIN`]).
    pub ran_ai: bool,
    pub status: DeviceStatus,
    pub via_recovery: bool,
    /// The recovery key it came back with — the account's at its recovery
    /// join — so that only the words it knows go with it (v3; write gate).
    pub via_recovery_key: Option<[u8; 32]>,
    /// The passkey slot it joined with, if it did.
    pub via_passkey: Option<String>,
    pub added_seq: u64,
    /// The entry that made it active: its addition, or (for a pending
    /// device) the approval or self-activation.
    pub activated_seq: Option<u64>,
    /// The identity keys it renewed away from, oldest first
    /// (`RotateHostKey`; `docs/host-identity-rotation.md` §3.4).
    pub retired: Vec<RetiredKeys>,
    /// The entry of its latest renewal, if it renewed.
    pub rotated_seq: Option<u64>,
}

/// Identity keys a device held before a renewal (`RotateHostKey`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetiredKeys {
    pub sign_key: [u8; 32],
    pub dh_key: [u8; 32],
    /// The renewal that retired them: they were the device's keys for every
    /// entry before this one ([`ChainState::keys_at`]).
    pub until_seq: u64,
    /// Whether that renewal was confirmed on the device itself
    /// ([`Assurance::OnDevice`]): a key it retired showing up again is
    /// recorded, not a reason to isolate the host (§3.8).
    pub by_assured: bool,
}

impl DeviceRecord {
    pub fn is_active(&self) -> bool {
        self.status == DeviceStatus::Active
    }

    pub fn flags(&self) -> Flags {
        Flags {
            host: self.host,
            admin: self.admin,
        }
    }

    /// An active host: what v2 called a current machine.
    pub fn is_current_host(&self) -> bool {
        self.is_active() && self.host
    }

    /// An active admin: what v2 called a current full device.
    pub fn is_current_admin(&self) -> bool {
        self.is_active() && self.admin
    }
}

/// A passkey slot as the chain has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotRecord {
    pub slot: PasskeySlot,
    /// The admin that registered it: removing that device voids the slot.
    pub set_by: String,
    pub added_seq: u64,
    /// Removed, or voided by a removal; a slot id is never used again.
    pub removed: bool,
}

/// A verifier's own sense of time for the rules that depend on it: a device
/// that joined with the recovery key (or a passkey) may activate itself only
/// once the verifier has known about its join for [`RECOVERY_DELAY_MS`]
/// ([`PASSKEY_DELAY_MS`]).
///
/// "Known about" means the verifier's own clock when it first applied the join
/// — never a timestamp anyone else wrote — so neither the hub nor the device
/// can backdate it. A verifier records first sightings as it goes and persists
/// them ([`ChainClock::first_seen`], [`ChainClock::restore`]), and comes back
/// with [`ChainClock::live`] from the seq after the last one it had seen — not
/// with [`ChainClock::history`], or a hub could hand it a join and its
/// activation together at the next start.
///
/// An activation that is itself history (before `live_from_seq`) is taken as
/// it is: a device that joins an account trusts the account that let it in. A
/// *pending* join in that history is not: its delay runs from when this
/// verifier first applied it, so an agent enrolled (or a browser opened) just
/// after a join still waits the full delay before it accepts the activation.
#[derive(Debug, Clone)]
pub struct ChainClock {
    now_ms: u64,
    live_from_seq: u64,
    first_seen: BTreeMap<u64, u64>,
}

impl ChainClock {
    /// For verifying history the verifier was not present for: no time gates.
    pub fn history() -> Self {
        Self {
            now_ms: 0,
            live_from_seq: u64::MAX,
            first_seen: BTreeMap::new(),
        }
    }

    /// For a verifier that has followed the chain live since `live_from_seq`.
    pub fn live(now_ms: u64, live_from_seq: u64) -> Self {
        Self {
            now_ms,
            live_from_seq,
            first_seen: BTreeMap::new(),
        }
    }

    pub fn set_now(&mut self, now_ms: u64) {
        self.now_ms = now_ms;
    }

    /// Whether this clock gates anything: a verifier that follows the chain
    /// live (an agent, a device) must use a live clock, never
    /// [`ChainClock::history`], or a recovered device could activate itself the
    /// moment its join arrived.
    pub fn is_live(&self) -> bool {
        self.live_from_seq != u64::MAX
    }

    pub fn now_ms(&self) -> u64 {
        self.now_ms
    }

    /// Note that entry `seq` was first seen now, unless it was seen before.
    /// [`ChainState::apply`] does this itself for every entry it accepts, so a
    /// verifier cannot forget to; it is public for restoring and for tests. A
    /// history clock records nothing (it has no "now").
    pub fn observe(&mut self, seq: u64) {
        if self.is_live() {
            self.first_seen.entry(seq).or_insert(self.now_ms);
        }
    }

    pub fn first_seen(&self) -> &BTreeMap<u64, u64> {
        &self.first_seen
    }

    pub fn restore(&mut self, first_seen: BTreeMap<u64, u64>) {
        self.first_seen = first_seen;
    }

    /// `None` when the join at `join_seq` may be activated by the entry at
    /// `activation_seq` now (after `delay_ms`), or the time it may.
    pub(super) fn ready_at(&self, join_seq: u64, activation_seq: u64, delay_ms: u64) -> Option<u64> {
        if activation_seq < self.live_from_seq {
            return None;
        }
        let seen = self.first_seen.get(&join_seq).copied().unwrap_or(self.now_ms);
        let ready = seen.saturating_add(delay_ms);
        (self.now_ms < ready).then_some(ready)
    }
}

/// An admin device's signed statement that, at `time_ms`, the chain it saw
/// ended at `seq` with `head`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attestation {
    pub account: String,
    pub device: String,
    pub seq: u64,
    pub head: [u8; 32],
    pub time_ms: u64,
    pub signature: [u8; 64],
}

impl Attestation {
    pub(super) fn body(account: &str, device: &str, seq: u64, head: &[u8; 32], time_ms: u64) -> Vec<u8> {
        let mut out = Vec::new();
        put_str16(&mut out, account);
        put_str16(&mut out, device);
        out.extend_from_slice(&seq.to_be_bytes());
        out.extend_from_slice(head);
        out.extend_from_slice(&time_ms.to_be_bytes());
        out
    }

    /// Attest to `state` as device `device`.
    pub fn create(state: &ChainState, device: &str, key: &SigningKey, time_ms: u64) -> Attestation {
        let body = Self::body(state.account(), device, state.seq(), &state.head(), time_ms);
        Attestation {
            account: state.account().into(),
            device: device.into(),
            seq: state.seq(),
            head: state.head(),
            time_ms,
            signature: sig::sign(key, sig::CHAIN_ATTEST, &body),
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Self::body(&self.account, &self.device, self.seq, &self.head, self.time_ms);
        out.extend_from_slice(&self.signature);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ChainError> {
        let mut r = Reader::new(bytes);
        let account = r.str16("account id", MAX_ID_LEN)?;
        let device = r.str16("device id", MAX_ID_LEN)?;
        let seq = r.u64()?;
        let head = r.array()?;
        let time_ms = r.u64()?;
        let signature = r.array()?;
        r.finish()?;
        Ok(Self {
            account,
            device,
            seq,
            head,
            time_ms,
            signature,
        })
    }
}

/// How current a verifier's view of the chain is, by others' attestations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Freshness {
    /// Another admin device vouched for exactly this head within the window.
    Fresh,
    /// Nobody else has vouched for this head recently; `newest_ms` is the
    /// newest usable attestation's time, if there was one.
    Stale { newest_ms: Option<u64> },
    /// A device has seen entries beyond this view: fetch them first.
    Behind { seq: u64 },
}
