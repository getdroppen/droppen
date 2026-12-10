//! The device chain: the signed, append-only list of the devices that belong
//! to an account.
//!
//! It is the root of every trust decision the hub cannot be allowed to make:
//! an agent accepts a Noise handshake only from a device key the chain lists
//! (and only from one its host accepts control from), accepts a key delivery
//! only from an admin device the chain lists, and a device encrypts only to a
//! machine key the chain lists. The hub stores and serves the chain and can
//! neither add to it nor (undetectably, see below) take from it.
//!
//! # One kind of member: the device (chain v3)
//!
//! Every endpoint is a **device** with one identity (an Ed25519 signing key and
//! an X25519 key) and two flags (`docs/local-aggregator.md` §3):
//!
//! - **host** (可运行 AI): it runs an agent, can be connected to, and has a
//!   machine key `MK` per epoch for its streams. Declared when it joins and
//!   signed in by an admin; [`Action::SetHost`] only stops or restarts it.
//! - **admin** (可管理账号): it signs entries, holds the user key `UK`, attests
//!   and delivers keys. The one switch ([`Action::SetAdmin`]); nobody grants
//!   it to themselves, and the last admin can neither lose it nor be removed.
//!
//! Every device may *control* (open a channel to a host), subject to the
//! host's [`Accept`] policy: by default a host accepts control only from admin
//! devices; host-to-host (or any other non-admin) control is allowed only when
//! an admin says so with [`Action::SetAccept`] ([`ChainState::may_control`]).
//!
//! # Two encodings, one state
//!
//! Entries carry a version byte, which the signature covers. Version 2 is the
//! older model — devices (`full` or limited) and machines as two kinds — and
//! version 3 the one above. A chain is a v2 prefix and then, once its first v3
//! entry lands, v3 entries only ([`ChainState::is_v3`]). A verifier maps v2
//! entries onto the v3 state deterministically: a full device (genesis, an
//! added full device, a recovered one) is an admin; a limited device is a
//! plain device; a machine is a host that is not an admin. Replaying a v2
//! chain gives the same devices, the same machines (= active hosts) and the
//! same errors as before.
//!
//! **No way back.** Once a chain holds a v3 entry, a verifier that reads only
//! v2 refuses the whole chain: readers must never be rolled back below the
//! first release that reads v3 (the hub's `DROPPEN_HUB_CHAIN_V3` gate exists so
//! that no account gets a v3 entry before all of its hosts read them).
//!
//! # Entries
//!
//! Each entry names its account, its `seq` (0 for genesis, then +1 each), the
//! hash of the entry before it, a timestamp, who signed it and one action. It is
//! a fixed binary layout ([`Draft::encode`]) — never JSON, so there is exactly
//! one byte string to sign and hash — signed with Ed25519 under the
//! `rh/v1 chain-entry` label ([`crate::sig`]).
//!
//! # Who may sign what ([`ChainState::apply`])
//!
//! - **Genesis** (`Genesis`, `Genesis3`) is the only entry the account key `AK`
//!   ever signs. `AK` is the account's root *identity* — the fingerprint every
//!   machine pins at enrollment — not a standing authority: the device that
//!   creates the account signs genesis and then destroys `AK`.
//! - Ordinary entries are signed by a **current, active admin device** with
//!   its own key. Within a batch, entries take effect in order: an admin that
//!   demoted itself signs nothing after that.
//! - The **recovery key** `RSK` signs exactly two things: `RecoveryJoin` (a
//!   new *admin* device, which starts **pending**) and `ActivateRecovered`.
//! - A **passkey slot** (`Passkey(slot)`, registered by an admin with
//!   `PasskeySlotSet`) signs exactly two things: a pending `AddDevice3` with no
//!   flags, and that device's `PasskeyActivate` once the verifier has known
//!   about the join for [`PASSKEY_DELAY_MS`] (`docs/passkeys.md` §4.4).
//! - A pending device can neither sign entries nor be authorised by an agent.
//!   It becomes active when an admin signs `ApproveDevice`, or when it
//!   activates itself after the delay ([`ChainClock`]).
//! - Only a host has machine keys: `KeyEpochs` commits `MK` epochs only for
//!   current hosts, and a host that joins (or restarts hosting) must have its
//!   first new `MK` epoch committed in the very next entry.
//! - Ids are never reused; keys must be canonical, valid and not of small
//!   order; unknown flag bits and non-canonical lists are refused.
//! - A current host renews its identity key with [`Action::RotateHostKey`]
//!   (`docs/host-identity-rotation.md` §3.4): an admin signs the entry, the
//!   host's current key and its new key sign the proof inside it
//!   ([`host_rotate_body`]), the new keys are ones the chain never named, and
//!   its next machine key epoch comes in the very next entry. The id and
//!   everything the chain says about it stay; the old keys are kept as
//!   [`RetiredKeys`] ([`ChainState::keys_at`]) and never name a device again
//!   ([`rules::KEY_RETIRED`]). An admin may set the account to take only
//!   renewals confirmed on the device ([`Action::SetRenewalPolicy`]), and
//!   pause control over hosts while they renew ([`Action::RenewalPause`]): an
//!   overlay on their accept policies that [`ChainState::may_control`]
//!   honours until the pause ends ([`ChainState::paused_edges`]).
//!
//! # Rollback and freezing
//!
//! A verifier remembers the highest `(seq, hash)` it has seen ([`Checkpoint`])
//! and refuses a chain that is shorter or different there. A hub can still
//! *withhold* new entries from one verifier; two things bound that: a device's
//! handshake carries its own chain view and the entries the agent may lack
//! ([`crate::handshake`]), and admin devices sign [`Attestation`]s of the head
//! they see, so an agent can tell whether anyone else has vouched for its view
//! recently ([`ChainState::freshness`]) — within [`CONTROL_FRESHNESS_MS`] to
//! be controlled at all, within [`MANAGE_FRESHNESS_MS`] for anything that
//! changes keys or who it is.

/// The v2 entry encoding's version byte (recovery keys carry their proof, and
/// key epochs are committed in the chain).
pub const VERSION: u8 = 2;
/// The v3 entry encoding's version byte: one kind of device, with flags.
pub const VERSION_3: u8 = 3;
/// What every entry hash covers before the entry.
pub const HASH_LABEL: &[u8] = b"rh/v1 chain-hash\0";
/// The longest account, device, machine or passkey slot id
/// ([`crate::codec::MAX_ID_LEN`], which the Noise prologue shares).
pub use crate::codec::MAX_ID_LEN;
/// How long a verifier must have known about a recovery-join before it accepts
/// the recovered device activating itself.
pub const RECOVERY_DELAY_MS: u64 = 24 * 60 * 60 * 1000;
/// How long a verifier must have known about a passkey join before it accepts
/// the device activating itself with its slot.
pub const PASSKEY_DELAY_MS: u64 = 24 * 60 * 60 * 1000;
/// How far in the future an attestation's clock may be.
pub const ATTESTATION_SKEW_MS: u64 = 5 * 60 * 1000;
/// What a key commitment hashes under.
pub const KEY_COMMIT_LABEL: &[u8] = b"rh/v1 key-commit\0";
/// The most machines one `KeyEpochs` entry may move on.
pub const MAX_KEY_COMMITS: usize = 256;
/// The most passkey slots an account may have at once.
pub const MAX_PASSKEY_SLOTS: usize = 8;
/// The most devices one `SetAccept` may name.
pub const MAX_ACCEPT_IDS: usize = 64;
/// How recently an admin must have vouched for a host's chain head for it to
/// accept control at all (a channel, sessions, terminals, files).
pub const CONTROL_FRESHNESS_MS: u64 = 7 * 24 * 60 * 60 * 1000;
/// How recently an admin must have vouched for a host's chain head for it to
/// accept a management request (its machine key, its name, re-encryption).
pub const MANAGE_FRESHNESS_MS: u64 = 12 * 60 * 60 * 1000;

mod apply;
mod codec;
mod proofs;
mod query;
mod types;

pub use apply::{rules, ChainState};
pub use proofs::{
    check_rotate_confirm, host_rotate_body, host_rotate_confirm, machine_key_commit, passkey_proof_body, recovery_keys, recovery_proof_body,
    recovery_seal_public, rotate_ack_body, rotate_confirm_mac, rotate_dispute_body, rotate_sas, sign_rotate_ack, sign_rotate_dispute,
    user_key_commit, verify_rotate_ack, Assurance, HostRotation, KeyCommit, KeyCommits, Operation, PasskeySlot, RecoveryKey, RecoveryKeys,
    ROTATE_CONFIRM_LABEL, ROTATE_SAS_LABEL,
};
pub use types::{
    Accept, Action, Attestation, ChainClock, ChainError, Checkpoint, DeviceInfo, DeviceKeys, DeviceRecord, DeviceStatus, DeviceV3, Draft, Entry,
    Flags, Freshness, MachineInfo, Merged, OpenPause, PausePhase, PauseRecord, RetiredKeys, Signer, SlotRecord, TrustRoot, MAX_PAUSE_EDGES,
    MAX_PAUSE_ENTRY_LEN, MAX_PAUSE_HOSTS,
};

/// The genesis draft for a new v2 account. The creating device signs it with
/// `AK` and then destroys `AK`.
pub fn genesis_draft(account: &str, account_key: [u8; 32], device: DeviceInfo, recovery_key: Option<RecoveryKey>, created_ms: u64) -> Draft {
    Draft {
        version: VERSION,
        account: account.into(),
        seq: 0,
        prev: [0; 32],
        created_ms,
        signer: Signer::Account,
        action: Action::Genesis {
            account_key,
            device,
            recovery_key,
        },
    }
}

/// The genesis draft for a new v3 account (its device must be an admin).
pub fn genesis3_draft(account: &str, account_key: [u8; 32], device: DeviceV3, recovery_key: Option<RecoveryKey>, created_ms: u64) -> Draft {
    Draft {
        version: VERSION_3,
        account: account.into(),
        seq: 0,
        prev: [0; 32],
        created_ms,
        signer: Signer::Account,
        action: Action::Genesis3 {
            account_key,
            device,
            recovery_key,
        },
    }
}

#[cfg(test)]
use ed25519_dalek::SigningKey;

#[cfg(test)]
pub(crate) mod tests;
