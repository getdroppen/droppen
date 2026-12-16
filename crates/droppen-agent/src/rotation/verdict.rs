//! What this device's chain says about its own keys ([`Verdict`]), and the
//! staged seeds it is judged against: those it keeps, the one the chain
//! names, and those set aside as expired.

#[cfg(doc)]
use super::{on_chain, rotate};
use super::{AgentFiles, AgentState, FileSeedStore, MachineIdentity, StagedSeed, ATTEMPT_MS, STAGED_FOR_MS};

/// What the chain says now about this device's own keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The keys it runs with (or the chain does not name it: an enrollment,
    /// a removal — handled elsewhere).
    Unchanged,
    /// Renewed to exactly its staged seed: promote it.
    Renewed,
    /// Renewed to keys that are neither the ones it runs with nor its staged
    /// seed's: somebody else renewed it ("renewed elsewhere").
    Foreign {
        /// The latest renewal of this device on the chain.
        seq: u64,
        /// The keys the chain names now, as the device list shows them.
        fingerprint: String,
    },
    /// Renewed to keys that are neither the ones it runs with nor any staged
    /// seed's that reads — while a staged seed's file does not read: the
    /// renewal may be to that one. Never taken for a replacement elsewhere:
    /// alarmed, and the link stops until the file is put right.
    Unreadable,
}

/// [`Verdict`] of `st`'s chain for a device running with `current`, with
/// `staged` staged (and, when `unreadable`, a staged seed whose file does not
/// read). Only a renewal makes a device's keys differ from what it holds (an
/// enrollment with other keys is refused where it completes,
/// [`super::link`]), so keys after one that are neither `current` nor any
/// staged seed's are somebody else's — unless a staged seed it cannot read
/// may hold them.
pub fn verdict(st: &AgentState, current: &MachineIdentity, staged: &[MachineIdentity], unreadable: bool) -> Verdict {
    let Some(record) = st.chain.as_ref().and_then(|c| c.device_record(&st.machine)) else {
        return Verdict::Unchanged;
    };
    let named = (record.info.sign_key, record.info.dh_key);
    if named == (current.sign_public(), current.dh_public()) {
        return Verdict::Unchanged;
    }
    if staged.iter().any(|s| named == (s.sign_public(), s.dh_public())) {
        return Verdict::Renewed;
    }
    match record.rotated_seq {
        Some(_) if unreadable => Verdict::Unreadable,
        Some(seq) => Verdict::Foreign {
            seq,
            fingerprint: droppen_proto::identity::device_fingerprint_text(&named.0, &named.1),
        },
        None => Verdict::Unchanged,
    }
}

/// Every staging of this instance this device keeps — waiting, and set aside
/// as expired — but the key in use; read only, nothing forgotten (another
/// process may call it).
pub(super) fn kept_stagings(store: &FileSeedStore, current: &MachineIdentity) -> Vec<StagedSeed> {
    let uuid = store.load().ok().flatten().map(|s| s.uuid);
    store
        .stagings()
        .unwrap_or_default()
        .into_iter()
        .chain(store.expired())
        .filter(|s| uuid.as_deref() == Some(s.uuid.as_str()) && s.identity().sign_public() != current.sign_public())
        .collect()
}

impl AgentFiles {
    /// [`verdict`] from this instance's files, changing none: every staging it
    /// keeps, waiting or set aside as expired.
    pub(super) fn stored_verdict(&self, st: &AgentState, current: &MachineIdentity) -> Verdict {
        let store = FileSeedStore::for_instance(self);
        let kept = kept_stagings(&store, current);
        verdict(st, current, &identities(&kept), !store.unreadable().is_empty())
    }
}

/// The keys `st`'s chain names for this device now, if it names it.
pub(in super::super) fn named_keys(st: &AgentState) -> Option<([u8; 32], [u8; 32])> {
    let record = st.chain.as_ref()?.device_record(&st.machine)?;
    Some((record.info.sign_key, record.info.dh_key))
}

/// A staging set aside as expired whose keys are the ones the chain names
/// (`keys`) after all — a renewal committed later than this device judged
/// possible: taken back among the stagings, to be signed in with and
/// promoted.
pub(super) fn restore_named(store: &FileSeedStore, keys: ([u8; 32], [u8; 32]), current: &MachineIdentity) {
    let uuid = store.load().ok().flatten().map(|s| s.uuid);
    let staged = store.expired().into_iter().find(|s| {
        let k = s.identity();
        uuid.as_deref() == Some(s.uuid.as_str()) && k.sign_public() != current.sign_public() && (k.sign_public(), k.dh_public()) == keys
    });
    if let Some(staged) = staged {
        tracing::warn!("the device chain names a staged identity key this device had set aside as expired: taking it back");
        if let Err(error) = store.restore(&staged.nonce) {
            tracing::error!(%error, "cannot take back a staged identity key the device chain names");
        }
    }
}

/// Of `stagings`, the one `st`'s chain names for this device, if any.
pub(crate) fn named<'a>(st: &AgentState, stagings: &'a [StagedSeed]) -> Option<&'a StagedSeed> {
    let record = st.chain.as_ref()?.device_record(&st.machine)?;
    stagings.iter().find(|s| {
        let k = s.identity();
        (record.info.sign_key, record.info.dh_key) == (k.sign_public(), k.dh_public())
    })
}

/// Why this device holds only a retired identity key (`link.rotation.reason`
/// of state `foreign`): a renewal on its own verified chain gave its id keys
/// it does not hold. Nothing else — a hub's word least of all — says so.
pub const FOREIGN_RENEWED_ELSEWHERE: &str = "renewed_elsewhere";
/// `link.rotation.reason` of state `refused`: the hub refuses the key in
/// use as `rotated`, and no chain it served shows a renewal (yet).
pub const REFUSED_ROTATED: &str = "rotated";
/// `link.rotation.reason` of state `unreadable`.
pub const UNREADABLE_REASON: &str = "staged_key_unreadable";

/// What this device says about holding only a retired key — in the alarm,
/// the logs and `agent status` — worded for the likeliest case too: this
/// computer's own backup from before a renewal.
pub const REPLACED_ELSEWHERE: &str = "This device's identity key was replaced elsewhere (for example, it was restored from a \
     backup made before a renewal, or another copy of its old key renewed it). To keep using it here, add it again under a \
     new identity.";

impl AgentFiles {
    /// The staged seeds this device may use, oldest first: this instance's, and
    /// not the key in use (any other is forgotten here). Whether one expired is
    /// judged only where that is safe (the hub's `drop_expired`, and [`rotate`]): a renewal
    /// committed while this device was away may name any staging the hub took.
    pub(in super::super) fn staged_seeds(&self, current: &MachineIdentity) -> Vec<StagedSeed> {
        let store = FileSeedStore::for_instance(self);
        let uuid = store.load().ok().flatten().map(|s| s.uuid);
        let mut out = Vec::new();
        for staged in store.stagings().unwrap_or_default() {
            let why = if uuid.as_deref() != Some(staged.uuid.as_str()) {
                Some("it belongs to another instance")
            } else if staged.identity().sign_public() == current.sign_public() {
                Some("it is the key in use")
            } else {
                None
            };
            match why {
                Some(why) => {
                    tracing::warn!(why, "forgetting a staged identity key");
                    if let Err(error) = store.discard_staged(&staged.nonce) {
                        tracing::error!(%error, "cannot forget a staged identity key");
                    }
                }
                None => out.push(staged),
            }
        }
        out
    }
}

/// The keys of `stagings`.
pub(in super::super) fn identities(stagings: &[StagedSeed]) -> Vec<MachineIdentity> {
    stagings.iter().map(StagedSeed::identity).collect()
}

/// When no renewal can name `staged` any more: 24 h after the hub took it
/// (the hub's staging expires) — or, for one the hub never confirmed, once
/// the attempt it was made for is over ([`ATTEMPT_MS`]).
pub(super) fn expiry(staged: &StagedSeed) -> u64 {
    match staged.accepted_ms {
        Some(at) => at.saturating_add(STAGED_FOR_MS),
        None => staged.created_ms.saturating_add(ATTEMPT_MS),
    }
}

impl AgentFiles {
    /// The key in use signed in at `since`: the hub had not retired it then — a
    /// commit retires it in the same step — so no staging that expired before
    /// `since` was ever committed, nor can be by an honest hub. But that rests
    /// on the hub's word (it took the sign-in), so those are set aside, never
    /// deleted: never tried at sign-in again, and taken back if
    /// this device's own verified chain names one after all ([`on_chain`]). One
    /// whose keys that chain names now (`named`, [`named_keys`]) is never set aside.
    pub(in super::super) fn set_aside_expired_stagings(&self, named: Option<([u8; 32], [u8; 32])>, current: &MachineIdentity, since: u64) {
        let store = FileSeedStore::for_instance(self);
        for staged in &self.staged_seeds(current) {
            let keys = staged.identity();
            if expiry(staged) < since && named != Some((keys.sign_public(), keys.dh_public())) {
                tracing::info!("setting aside a staged identity key no renewal should take any more");
                if let Err(error) = store.expire(&staged.nonce) {
                    tracing::error!(%error, "cannot set aside a staged identity key");
                }
            }
        }
    }
}
