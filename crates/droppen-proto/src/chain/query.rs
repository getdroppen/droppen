//! Read-only state queries, authorization checks, freshness evaluation and
//! next-entry drafting for [`ChainState`].

use std::collections::BTreeSet;

use crate::sig;

use super::{
    machine_key_commit, rotate_dispute_body, user_key_commit, Accept, Action, Attestation, ChainError, ChainState, Checkpoint, DeviceKeys,
    DeviceRecord, DeviceStatus, Draft, Entry, Freshness, OpenPause, PauseRecord, RetiredKeys, Signer, SlotRecord, ATTESTATION_SKEW_MS, VERSION,
    VERSION_3,
};
#[cfg(doc)]
use super::{rules, CONTROL_FRESHNESS_MS, MANAGE_FRESHNESS_MS};

impl ChainState {
    /// The entries after seq `seq` (all of them for `None`): what a verifier
    /// learnt since it stood at `seq`.
    pub fn entries_after(&self, seq: Option<u64>) -> &[Entry] {
        let from = seq.map_or(0, |s| usize::try_from(s.saturating_add(1)).unwrap_or(usize::MAX));
        &self.entries[from.min(self.entries.len())..]
    }

    pub fn account(&self) -> &str {
        &self.account
    }

    pub fn account_key(&self) -> [u8; 32] {
        self.account_key
    }

    pub fn recovery_key(&self) -> Option<[u8; 32]> {
        self.recovery_key
    }

    /// Whether the chain holds a v3 entry (and so takes no more v2 ones).
    pub fn is_v3(&self) -> bool {
        self.v3_from.is_some()
    }

    /// The seq of the chain's first v3 entry.
    pub fn v3_from(&self) -> Option<u64> {
        self.v3_from
    }

    /// A host that joined or restarted hosting in the last entry and still
    /// awaits its machine key epoch: a batch must not end here.
    pub fn host_key_due(&self) -> Option<&str> {
        self.host_key_due.as_deref()
    }

    /// Whether the account asks for every renewal to be confirmed on the
    /// device (`SetRenewalPolicy`; off until an admin turns it on).
    pub fn always_assured(&self) -> bool {
        self.always_assured
    }

    /// The entry that last set the renewal policy, if any did.
    pub fn renewal_policy_seq(&self) -> Option<u64> {
        self.renewal_policy_seq
    }

    /// The renewal pauses still open (§3.4 rule 10), oldest first.
    pub fn open_pauses(&self) -> Vec<OpenPause> {
        let mut open: Vec<OpenPause> = self
            .pauses
            .iter()
            .filter(|(_, p)| p.end.is_none())
            .map(|(op, p)| OpenPause {
                op: *op,
                start_seq: p.start_seq,
                signer: p.signer.clone(),
                removals: p.removals.clone(),
            })
            .collect();
        open.sort_by_key(|p| p.start_seq);
        open
    }

    /// Any renewal pause the chain started, by op, open or ended.
    pub fn pause(&self, op: &[u8; 16]) -> Option<&PauseRecord> {
        self.pauses.get(op)
    }

    /// The ids host `host` stops accepting while renewal pauses are open
    /// (§3.4 rule 10): every open pause's removals for it, sorted, once each.
    /// [`ChainState::may_control`] refuses them, whatever the host's
    /// [`ChainState::base_accept`] says.
    pub fn paused_edges(&self, host: &str) -> Vec<String> {
        let ids: BTreeSet<&String> = self
            .pauses
            .values()
            .filter(|p| p.end.is_none())
            .flat_map(|p| p.removals.iter().filter(|(h, _)| h == host).flat_map(|(_, ids)| ids))
            .collect();
        ids.into_iter().cloned().collect()
    }

    /// The accept policy `SetAccept` set for `host` — the base a renewal
    /// pause overlays, and never edits ([`ChainState::accept_policy`]).
    pub fn base_accept(&self, host: &str) -> Accept {
        self.accept_policy(host)
    }

    /// How many user key epochs are committed (the next one's number).
    pub fn user_key_epochs(&self) -> u32 {
        self.user_keys.len() as u32
    }

    /// The newest committed user key epoch.
    pub fn latest_user_epoch(&self) -> Option<u32> {
        self.user_key_epochs().checked_sub(1)
    }

    /// How many key epochs are committed for `machine`.
    pub fn machine_key_epochs(&self, machine: &str) -> u32 {
        self.machine_keys.get(machine).map_or(0, |v| v.len() as u32)
    }

    /// The newest committed key epoch of `machine`.
    pub fn latest_machine_epoch(&self, machine: &str) -> Option<u32> {
        self.machine_key_epochs(machine).checked_sub(1)
    }

    /// `key` is user key epoch `epoch` as the chain committed it.
    pub fn check_user_key(&self, epoch: u32, key: &[u8]) -> Result<(), ChainError> {
        let committed = self
            .user_keys
            .get(epoch as usize)
            .ok_or(ChainError::UncommittedKey { id: String::new(), epoch })?;
        if *committed != user_key_commit(&self.account, epoch, key) {
            return Err(ChainError::KeyMismatch { id: String::new(), epoch });
        }
        Ok(())
    }

    /// `key` is `machine`'s key epoch `epoch` as the chain committed it.
    pub fn check_machine_key(&self, machine: &str, epoch: u32, key: &[u8]) -> Result<(), ChainError> {
        let committed = self
            .machine_keys
            .get(machine)
            .and_then(|v| v.get(epoch as usize))
            .ok_or_else(|| ChainError::UncommittedKey { id: machine.into(), epoch })?;
        if *committed != machine_key_commit(&self.account, machine, epoch, key) {
            return Err(ChainError::KeyMismatch { id: machine.into(), epoch });
        }
        Ok(())
    }

    /// The seq of the last entry.
    pub fn seq(&self) -> u64 {
        self.hashes.len() as u64 - 1
    }

    /// The hash of the last entry.
    pub fn head(&self) -> [u8; 32] {
        *self.hashes.last().expect("a state always has its genesis")
    }

    /// The hash of the genesis entry: what an enrolled agent pins.
    pub fn genesis_hash(&self) -> [u8; 32] {
        self.hashes[0]
    }

    /// Every entry, genesis first: what a verifier persists to re-verify on boot.
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// The hash of entry `seq`, if this view has it.
    pub fn hash_at(&self, seq: u64) -> Option<[u8; 32]> {
        self.hashes.get(usize::try_from(seq).ok()?).copied()
    }

    pub fn checkpoint(&self) -> Checkpoint {
        Checkpoint {
            seq: self.seq(),
            head: self.head(),
        }
    }

    /// The last `n` entries: what a device sends an agent that may lag behind.
    pub fn suffix(&self, n: usize) -> &[Entry] {
        &self.entries[self.entries.len().saturating_sub(n)..]
    }

    /// Refuse this chain if it does not extend what was seen before.
    pub fn check_extends(&self, seen: &Checkpoint) -> Result<(), ChainError> {
        if self.seq() < seen.seq {
            return Err(ChainError::Rollback {
                seen: seen.seq,
                offered: self.seq(),
            });
        }
        if self.hashes[seen.seq as usize] != seen.head {
            return Err(ChainError::Fork { seq: seen.seq });
        }
        Ok(())
    }

    /// A current, active device (any flags: hosts are devices too).
    pub fn device(&self, id: &str) -> Option<&DeviceRecord> {
        self.devices.get(id).filter(|d| d.is_active())
    }

    /// Any device the chain has ever named, in whatever state.
    pub fn device_record(&self, id: &str) -> Option<&DeviceRecord> {
        self.devices.get(id)
    }

    /// The identity keys device `id` renewed away from, oldest first (none
    /// for a device the chain does not name).
    pub fn retired_keys(&self, id: &str) -> &[RetiredKeys] {
        self.devices.get(id).map_or(&[], |d| d.retired.as_slice())
    }

    /// Device `id`'s keys as they stood once entry `seq` had taken effect:
    /// the old keys before a renewal, the new ones from it on. `None` before
    /// the device joined, or past this view. What a stored stream head or a
    /// dispute's signed login is checked against
    /// (`docs/host-identity-rotation.md` §3.8, §5.4).
    pub fn keys_at(&self, id: &str, seq: u64) -> Option<DeviceKeys> {
        let d = self.devices.get(id)?;
        if seq < d.added_seq || seq > self.seq() {
            return None;
        }
        let (sign_key, dh_key) = d
            .retired
            .iter()
            .find(|r| seq < r.until_seq)
            .map_or((d.info.sign_key, d.info.dh_key), |r| (r.sign_key, r.dh_key));
        Some(DeviceKeys {
            id: id.to_string(),
            sign_key,
            dh_key,
        })
    }

    /// Whether `signature` disputes the renewal at `seq` of `host`
    /// ([`rotate_dispute_body`]): entry `seq` of this view is a
    /// `RotateHostKey` for `host`, the statement is over that entry's hash and
    /// the sign key it put in, and it is signed by the sign key that entry
    /// retired (`keys_at(host, seq - 1)`). A hub cannot forge one; it can only
    /// withhold it.
    pub fn verify_rotate_dispute(&self, host: &str, seq: u64, signature: &[u8; 64]) -> bool {
        let Some(entry) = usize::try_from(seq).ok().and_then(|i| self.entries.get(i)) else {
            return false;
        };
        let Action::RotateHostKey(r) = &entry.draft.action else {
            return false;
        };
        if r.host != host {
            return false;
        }
        let (Some(hash), Some(retired)) = (self.hash_at(seq), seq.checked_sub(1).and_then(|s| self.keys_at(host, s))) else {
            return false;
        };
        sig::verify(
            &retired.sign_key,
            sig::ROTATE_DISPUTE,
            &rotate_dispute_body(&self.account, host, seq, &hash, &r.sign_key),
            signature,
        )
    }

    /// Whether `key` is one a renewal retired — any device's, sign or DH
    /// ([`RetiredKeys`]): such a key never names a device again
    /// ([`rules::KEY_RETIRED`]).
    pub fn is_retired_key(&self, key: &[u8; 32]) -> bool {
        self.devices
            .values()
            .any(|d| d.retired.iter().any(|r| r.sign_key == *key || r.dh_key == *key))
    }

    /// Whether any device the chain ever named — in whatever state — holds
    /// or held `key`, as its sign or its DH key.
    pub fn ever_named(&self, key: &[u8; 32]) -> bool {
        self.devices
            .values()
            .any(|d| d.info.sign_key == *key || d.info.dh_key == *key || d.retired.iter().any(|r| r.sign_key == *key || r.dh_key == *key))
    }

    /// A current host: an active device that runs AI (v2: a current machine).
    pub fn machine(&self, id: &str) -> Option<&DeviceRecord> {
        self.devices.get(id).filter(|d| d.is_current_host())
    }

    /// A current admin device (v2: a current full device).
    pub fn admin(&self, id: &str) -> Option<&DeviceRecord> {
        self.devices.get(id).filter(|d| d.is_current_admin())
    }

    /// Every device the chain ever named, hosts included, by id.
    pub fn devices(&self) -> impl Iterator<Item = &DeviceRecord> {
        self.devices.values()
    }

    /// Every device the chain ever named that is (or was, when removed) a
    /// host, by id.
    pub fn hosts(&self) -> impl Iterator<Item = &DeviceRecord> {
        self.devices.values().filter(|d| d.host)
    }

    /// The active admin devices, by id.
    pub fn admins(&self) -> impl Iterator<Item = &DeviceRecord> {
        self.devices.values().filter(|d| d.is_current_admin())
    }

    /// A current passkey slot.
    pub fn slot(&self, slot: &str) -> Option<&SlotRecord> {
        self.slots.get(slot).filter(|s| !s.removed)
    }

    /// Every passkey slot the chain ever named, by id.
    pub fn slots(&self) -> impl Iterator<Item = &SlotRecord> {
        self.slots.values()
    }

    /// Whom host `host` accepts control from besides admin devices.
    pub fn accept_policy(&self, host: &str) -> Accept {
        self.accept.get(host).cloned().unwrap_or_default()
    }

    /// Devices that joined with the recovery key and are not yet active: what
    /// every device and agent should be alerting about.
    pub fn pending_recoveries(&self) -> Vec<(&str, u64)> {
        self.pending(|d| d.via_recovery)
    }

    /// Devices that joined with a passkey slot and are not yet active.
    pub fn pending_passkey_joins(&self) -> Vec<(&str, u64)> {
        self.pending(|d| d.via_passkey.is_some())
    }

    fn pending(&self, which: impl Fn(&DeviceRecord) -> bool) -> Vec<(&str, u64)> {
        self.devices
            .values()
            .filter(|d| which(d))
            .filter_map(|d| match d.status {
                DeviceStatus::Pending { join_seq } => Some((d.info.id.as_str(), join_seq)),
                _ => None,
            })
            .collect()
    }

    /// The check behind a handshake: `dh_key` is the key of current, active
    /// device `id`. A pending device is refused. (Whether the host accepts
    /// control from it is [`ChainState::may_control`].)
    pub fn authorize_device(&self, id: &str, dh_key: &[u8; 32]) -> Result<(), ChainError> {
        match self.device(id) {
            Some(d) if &d.info.dh_key == dh_key => Ok(()),
            _ => Err(ChainError::UnknownDevice(id.to_string())),
        }
    }

    /// Whether device `device` may control host `host` — open a channel to
    /// it at all (`docs/local-aggregator.md` §3.1, "谁可以控制我"): never
    /// itself; only a current device to a current host; an admin device
    /// always; any other device only when the host's [`Accept`] policy names
    /// it (or all). Agents enforce this at admission; the hub trims tickets by
    /// it as defence in depth.
    pub fn may_control(&self, device: &str, host: &str) -> Result<(), ChainError> {
        if device == host {
            return Err(ChainError::SelfControl);
        }
        let requester = self.device(device).ok_or_else(|| ChainError::UnknownDevice(device.to_string()))?;
        let refuse = |reason| ChainError::NotAccepted {
            device: device.to_string(),
            host: host.to_string(),
            reason,
        };
        if self.machine(host).is_none() {
            return Err(refuse("not a current host of this account"));
        }
        // §3.4 rule 10: while a renewal pause is open, the host's effective
        // accept is its base minus the pause's removals. A start never names
        // a current admin (D1); a device made admin while paused stays paused
        // until the pause ends (a pause only ever narrows).
        if self.paused_edges(host).iter().any(|id| id == device) {
            return Err(refuse("control is paused while identity keys are renewed"));
        }
        if requester.admin {
            return Ok(());
        }
        match self.accept.get(host) {
            None | Some(Accept::Admins) => Err(refuse("the host accepts control only from admin devices")),
            Some(Accept::All) => Ok(()),
            Some(Accept::Devices(ids)) if ids.iter().any(|i| i == device) => Ok(()),
            Some(Accept::Devices(_)) => Err(refuse("the host does not accept control from this device")),
        }
    }

    /// The current hosts that accept control from `device` — each one
    /// [`ChainState::may_control`] allows — in id order: what it may reach,
    /// and so whose machine keys it may hold (review D2: machine keys follow
    /// the accept policy; `docs/local-aggregator.md` S1-4). Never the device
    /// itself; every other current host for an admin; none for a device that
    /// is not current.
    pub fn hosts_admitting<'a>(&'a self, device: &'a str) -> impl Iterator<Item = &'a DeviceRecord> + 'a {
        self.devices
            .values()
            .filter(move |d| d.is_current_host() && self.may_control(device, &d.info.id).is_ok())
    }

    /// [`ChainState::authorize_device`] and [`ChainState::may_control`]: what
    /// an agent checks before it lets a device in.
    pub fn authorize_control(&self, device: &str, dh_key: &[u8; 32], host: &str) -> Result<(), ChainError> {
        if device == host {
            return Err(ChainError::SelfControl);
        }
        self.authorize_device(device, dh_key)?;
        self.may_control(device, host)
    }

    /// The X25519 key of `id` if it is an active *admin* device: the only
    /// kind of sender whose sealed keys a recipient accepts ([`crate::wrap`]).
    pub fn full_device_key(&self, id: &str) -> Result<[u8; 32], ChainError> {
        match self.admin(id) {
            Some(d) => Ok(d.info.dh_key),
            None => Err(ChainError::UnknownDevice(id.to_string())),
        }
    }

    /// Check one attestation against this view: only an admin attests.
    pub fn check_attestation(&self, att: &Attestation) -> Result<(), ChainError> {
        if att.account != self.account {
            return Err(ChainError::BadAttestation("another account"));
        }
        let device = self.admin(&att.device).ok_or(ChainError::BadAttestation("not a current full device"))?;
        let body = Attestation::body(&att.account, &att.device, att.seq, &att.head, att.time_ms);
        if !sig::verify(&device.info.sign_key, sig::CHAIN_ATTEST, &body, &att.signature) {
            return Err(ChainError::BadAttestation("bad signature"));
        }
        match self.hash_at(att.seq) {
            None => Err(ChainError::Behind { seq: att.seq }),
            Some(hash) if hash != att.head => Err(ChainError::Fork { seq: att.seq }),
            Some(_) => Ok(()),
        }
    }

    /// Whether some admin device has vouched for this exact head within
    /// `max_age_ms` — what an agent requires before it opens any channel to
    /// `requester` ([`CONTROL_FRESHNESS_MS`]) and again before each management
    /// request ([`MANAGE_FRESHNESS_MS`]), so that a hub withholding a removal
    /// cannot keep a removed device in business indefinitely.
    ///
    /// Who counts: any current admin device other than the requester, or the
    /// requester itself when it is the sole active admin. (M2 had added a
    /// day's distrust of self-attestations after recoveries and removals; a
    /// thief defeats it in seconds by adding a puppet device, while it locked
    /// the honest user out, so it went in favour of alerting every device and
    /// machine about each change to who is in the account — architecture doc
    /// §7.)
    ///
    /// A fork is an error (raise the alarm); an attestation from beyond this
    /// view is `Behind`.
    pub fn freshness(&self, requester: &str, attestations: &[Attestation], now_ms: u64, max_age_ms: u64) -> Result<Freshness, ChainError> {
        let sole = self.admins().count() == 1;
        let self_counts = sole;
        let mut newest: Option<u64> = None;
        let mut behind: Option<u64> = None;
        for att in attestations {
            match self.check_attestation(att) {
                Ok(()) => {}
                Err(ChainError::Behind { seq }) => {
                    behind = Some(behind.map_or(seq, |b| b.max(seq)));
                    continue;
                }
                Err(fork @ ChainError::Fork { .. }) => return Err(fork),
                Err(_) => continue,
            }
            let counts = att.device != requester || self_counts;
            if !counts || att.seq != self.seq() || att.time_ms > now_ms.saturating_add(ATTESTATION_SKEW_MS) {
                continue;
            }
            newest = Some(newest.map_or(att.time_ms, |n| n.max(att.time_ms)));
        }
        if let Some(seq) = behind {
            return Ok(Freshness::Behind { seq });
        }
        Ok(match newest {
            Some(t) if now_ms.saturating_sub(t) <= max_age_ms => Freshness::Fresh,
            other => Freshness::Stale { newest_ms: other },
        })
    }

    /// The next entry, unsigned. Its version is the action's own, or — for
    /// the four actions both versions share — the chain's (v3 once it holds a
    /// v3 entry).
    pub fn draft(&self, signer: Signer, action: Action, created_ms: u64) -> Draft {
        let version = action.fixed_version().unwrap_or(if self.is_v3() { VERSION_3 } else { VERSION });
        Draft {
            version,
            account: self.account.clone(),
            seq: self.seq() + 1,
            prev: self.head(),
            created_ms,
            signer,
            action,
        }
    }
}

pub(super) fn keys_of(id: &str, sign_key: &[u8; 32], dh_key: &[u8; 32]) -> DeviceKeys {
    DeviceKeys {
        id: id.to_string(),
        sign_key: *sign_key,
        dh_key: *dh_key,
    }
}
