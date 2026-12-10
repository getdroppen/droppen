//! Canonical binary encoding and decoding for chain drafts and entries.

use ed25519_dalek::SigningKey;
use sha2::{Digest, Sha256};

use crate::codec::{put_count, put_str16, DecodeError, Reader};
use crate::sig;

use super::{
    Accept, Action, Assurance, ChainError, DeviceInfo, DeviceV3, Draft, Entry, Flags, HostRotation, KeyCommit, KeyCommits, MachineInfo, PasskeySlot,
    PausePhase, RecoveryKey, Signer, HASH_LABEL, MAX_ACCEPT_IDS, MAX_ID_LEN, MAX_KEY_COMMITS, MAX_PAUSE_EDGES, MAX_PAUSE_HOSTS, VERSION, VERSION_3,
};

pub(super) fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_ID_LEN && id.bytes().all(|b| b.is_ascii_graphic())
}

fn put_recovery_key(out: &mut Vec<u8>, key: &Option<RecoveryKey>) {
    match key {
        None => out.push(0),
        Some(k) => {
            out.push(1);
            out.extend_from_slice(&k.key);
            out.extend_from_slice(&k.proof);
        }
    }
}

fn get_recovery_key(r: &mut Reader<'_>) -> Result<Option<RecoveryKey>, DecodeError> {
    match r.u8()? {
        0 => Ok(None),
        1 => Ok(Some(RecoveryKey {
            key: r.array()?,
            proof: r.array()?,
        })),
        _ => Err(DecodeError::Invalid("key presence flag")),
    }
}

fn get_bool(r: &mut Reader<'_>, what: &'static str) -> Result<bool, DecodeError> {
    match r.u8()? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(DecodeError::Invalid(what)),
    }
}

fn put_commit(out: &mut Vec<u8>, c: &KeyCommit) {
    out.extend_from_slice(&c.epoch.to_be_bytes());
    out.extend_from_slice(&c.hash);
}

fn get_commit(r: &mut Reader<'_>) -> Result<KeyCommit, DecodeError> {
    Ok(KeyCommit {
        epoch: r.u32()?,
        hash: r.array()?,
    })
}

/// `u8 has_user [commit] | u16 n | (str16 machine | commit)*`, a commit
/// being `u32 epoch | hash 32`.
fn put_key_commits(out: &mut Vec<u8>, k: &KeyCommits) {
    match &k.user {
        None => out.push(0),
        Some(c) => {
            out.push(1);
            put_commit(out, c);
        }
    }
    put_count(out, k.machines.len());
    for (machine, c) in &k.machines {
        put_str16(out, machine);
        put_commit(out, c);
    }
}

fn get_key_commits(r: &mut Reader<'_>) -> Result<KeyCommits, DecodeError> {
    let user = match r.u8()? {
        0 => None,
        1 => Some(get_commit(r)?),
        _ => return Err(DecodeError::Invalid("user key presence flag")),
    };
    let n = usize::from(r.u16()?);
    if n > MAX_KEY_COMMITS {
        return Err(DecodeError::TooLarge {
            what: "machine key commits",
            len: n,
            max: MAX_KEY_COMMITS,
        });
    }
    let mut machines = Vec::with_capacity(n);
    for _ in 0..n {
        let machine = r.str16("machine id", MAX_ID_LEN)?;
        machines.push((machine, get_commit(r)?));
    }
    Ok(KeyCommits { user, machines })
}

fn put_device(out: &mut Vec<u8>, device: &DeviceInfo) {
    put_str16(out, &device.id);
    out.extend_from_slice(&device.sign_key);
    out.extend_from_slice(&device.dh_key);
    out.push(u8::from(device.full));
}

fn get_device(r: &mut Reader<'_>) -> Result<DeviceInfo, DecodeError> {
    let id = r.str16("device id", MAX_ID_LEN)?;
    let sign_key = r.array()?;
    let dh_key = r.array()?;
    let full = match r.u8()? {
        0 => false,
        1 => true,
        _ => return Err(DecodeError::Invalid("device flags")),
    };
    Ok(DeviceInfo { id, sign_key, dh_key, full })
}

/// `str16 id | sign_key 32 | dh_key 32 | u8 flags`.
fn put_device3(out: &mut Vec<u8>, device: &DeviceV3) {
    put_str16(out, &device.id);
    out.extend_from_slice(&device.sign_key);
    out.extend_from_slice(&device.dh_key);
    out.push(device.flags.to_byte());
}

fn get_device3(r: &mut Reader<'_>) -> Result<DeviceV3, DecodeError> {
    Ok(DeviceV3 {
        id: r.str16("device id", MAX_ID_LEN)?,
        sign_key: r.array()?,
        dh_key: r.array()?,
        flags: Flags::from_byte(r.u8()?)?,
    })
}

/// `str16 slot | PAK 32 | proof 64 | cred_hash 32 | salt_nonce 32 | u8 grants | u8 self_activate`.
fn put_slot(out: &mut Vec<u8>, s: &PasskeySlot) {
    put_str16(out, &s.slot);
    out.extend_from_slice(&s.key);
    out.extend_from_slice(&s.proof);
    out.extend_from_slice(&s.cred_hash);
    out.extend_from_slice(&s.salt_nonce);
    out.push(s.grants);
    out.push(u8::from(s.self_activate));
}

fn get_slot(r: &mut Reader<'_>) -> Result<PasskeySlot, DecodeError> {
    Ok(PasskeySlot {
        slot: r.str16("passkey slot", MAX_ID_LEN)?,
        key: r.array()?,
        proof: r.array()?,
        cred_hash: r.array()?,
        salt_nonce: r.array()?,
        grants: r.u8()?,
        self_activate: get_bool(r, "self-activate flag")?,
    })
}

/// `u8 kind (0 admins, 1 all, 2 list) [| u16 n | str16 id × n]`, the list
/// non-empty, at most [`MAX_ACCEPT_IDS`], strictly ascending.
fn put_accept(out: &mut Vec<u8>, from: &Accept) {
    match from {
        Accept::Admins => out.push(0),
        Accept::All => out.push(1),
        Accept::Devices(ids) => {
            out.push(2);
            put_count(out, ids.len());
            for id in ids {
                put_str16(out, id);
            }
        }
    }
}

fn get_accept(r: &mut Reader<'_>) -> Result<Accept, DecodeError> {
    match r.u8()? {
        0 => Ok(Accept::Admins),
        1 => Ok(Accept::All),
        2 => {
            let n = usize::from(r.u16()?);
            if n == 0 {
                return Err(DecodeError::Invalid("an empty accept list"));
            }
            if n > MAX_ACCEPT_IDS {
                return Err(DecodeError::TooLarge {
                    what: "accept list",
                    len: n,
                    max: MAX_ACCEPT_IDS,
                });
            }
            let mut ids: Vec<String> = Vec::with_capacity(n);
            for _ in 0..n {
                let id = r.str16("device id", MAX_ID_LEN)?;
                if ids.last().is_some_and(|last| last.as_bytes() >= id.as_bytes()) {
                    return Err(DecodeError::Invalid("accept list order"));
                }
                ids.push(id);
            }
            Ok(Accept::Devices(ids))
        }
        other => Err(DecodeError::Unknown {
            what: "accept policy",
            value: other,
        }),
    }
}

/// `str16 host | sign_key 32 | dh_key 32 | u64 staged_seq | staged_head 32 |
/// nonce 16 | u8 assurance (0 or 1) | old_sig 64 | new_sig 64`.
fn put_rotation(out: &mut Vec<u8>, r: &HostRotation) {
    put_str16(out, &r.host);
    out.extend_from_slice(&r.sign_key);
    out.extend_from_slice(&r.dh_key);
    out.extend_from_slice(&r.staged_seq.to_be_bytes());
    out.extend_from_slice(&r.staged_head);
    out.extend_from_slice(&r.nonce);
    out.push(r.assurance.to_byte());
    out.extend_from_slice(&r.old_sig);
    out.extend_from_slice(&r.new_sig);
}

fn get_rotation(r: &mut Reader<'_>) -> Result<HostRotation, DecodeError> {
    Ok(HostRotation {
        host: r.str16("device id", MAX_ID_LEN)?,
        sign_key: r.array()?,
        dh_key: r.array()?,
        staged_seq: r.u64()?,
        staged_head: r.array()?,
        nonce: r.array()?,
        assurance: Assurance::from_byte(r.u8()?)?,
        old_sig: r.array()?,
        new_sig: r.array()?,
    })
}

/// `op 16 | u8 phase (0 start, 1 completed, 2 cancelled) | u16 n |
/// (str16 host | u16 m | str16 id × m) × n`: at most [`MAX_PAUSE_HOSTS`]
/// hosts and [`MAX_PAUSE_EDGES`] ids in all.
fn get_pause(r: &mut Reader<'_>) -> Result<Action, DecodeError> {
    let op = r.array()?;
    let phase = PausePhase::from_byte(r.u8()?)?;
    let n = usize::from(r.u16()?);
    if n > MAX_PAUSE_HOSTS {
        return Err(DecodeError::TooLarge {
            what: "renewal pause hosts",
            len: n,
            max: MAX_PAUSE_HOSTS,
        });
    }
    let mut removals = Vec::with_capacity(n);
    let mut edges = 0usize;
    for _ in 0..n {
        let host = r.str16("device id", MAX_ID_LEN)?;
        let m = usize::from(r.u16()?);
        edges += m;
        if edges > MAX_PAUSE_EDGES {
            return Err(DecodeError::TooLarge {
                what: "renewal pause edges",
                len: edges,
                max: MAX_PAUSE_EDGES,
            });
        }
        let mut ids = Vec::with_capacity(m);
        for _ in 0..m {
            ids.push(r.str16("device id", MAX_ID_LEN)?);
        }
        removals.push((host, ids));
    }
    Ok(Action::RenewalPause { op, phase, removals })
}

/// Whether `items` are strictly ascending by bytes: each once, in the one
/// order a renewal pause's removals take (§3.4 rule 10).
pub(super) fn ascending<'a>(items: impl IntoIterator<Item = &'a String>) -> bool {
    let mut last: Option<&String> = None;
    items.into_iter().all(|item| {
        let ok = last.is_none_or(|l| l.as_bytes() < item.as_bytes());
        last = Some(item);
        ok
    })
}

impl Draft {
    /// The bytes that are signed (after the label) and that, with the
    /// signature, are the entry.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(192);
        out.push(self.version);
        put_str16(&mut out, &self.account);
        out.extend_from_slice(&self.seq.to_be_bytes());
        out.extend_from_slice(&self.prev);
        out.extend_from_slice(&self.created_ms.to_be_bytes());
        match &self.signer {
            Signer::Account => out.push(0),
            Signer::Device(id) => {
                out.push(1);
                put_str16(&mut out, id);
            }
            Signer::Recovery => out.push(2),
            Signer::Passkey(slot) => {
                out.push(3);
                put_str16(&mut out, slot);
            }
        }
        out.push(self.action.kind());
        match &self.action {
            Action::Genesis {
                account_key,
                device,
                recovery_key,
            } => {
                out.extend_from_slice(account_key);
                put_device(&mut out, device);
                put_recovery_key(&mut out, recovery_key);
            }
            Action::Genesis3 {
                account_key,
                device,
                recovery_key,
            } => {
                out.extend_from_slice(account_key);
                put_device3(&mut out, device);
                put_recovery_key(&mut out, recovery_key);
            }
            Action::AddDevice(device) | Action::RecoveryJoin(device) => put_device(&mut out, device),
            Action::AddDevice3(device) | Action::RecoveryJoin3(device) => put_device3(&mut out, device),
            Action::RemoveDevice(id)
            | Action::RemoveMachine(id)
            | Action::ApproveDevice(id)
            | Action::ActivateRecovered(id)
            | Action::RemoveDevice3(id)
            | Action::PasskeySlotRemove(id)
            | Action::PasskeyActivate(id) => put_str16(&mut out, id),
            Action::AddMachine(machine) => {
                put_str16(&mut out, &machine.id);
                out.extend_from_slice(&machine.sign_key);
                out.extend_from_slice(&machine.dh_key);
            }
            Action::SetRecoveryKey(key) => put_recovery_key(&mut out, key),
            Action::KeyEpochs(k) => put_key_commits(&mut out, k),
            Action::SetAdmin { id, admin: flag } | Action::SetHost { id, host: flag } => {
                put_str16(&mut out, id);
                out.push(u8::from(*flag));
            }
            Action::PasskeySlotSet(slot) => put_slot(&mut out, slot),
            Action::SetAccept { host, from } => {
                put_str16(&mut out, host);
                put_accept(&mut out, from);
            }
            Action::RotateHostKey(r) => put_rotation(&mut out, r),
            Action::SetRenewalPolicy { always_assured } => out.push(u8::from(*always_assured)),
            Action::RenewalPause { op, phase, removals } => {
                out.extend_from_slice(op);
                out.push(phase.to_byte());
                put_count(&mut out, removals.len());
                for (host, ids) in removals {
                    put_str16(&mut out, host);
                    put_count(&mut out, ids.len());
                    for id in ids {
                        put_str16(&mut out, id);
                    }
                }
            }
        }
        out
    }

    pub fn sign(self, key: &SigningKey) -> Entry {
        let signature = sig::sign(key, sig::CHAIN_ENTRY, &self.encode());
        Entry { draft: self, signature }
    }
}

impl Entry {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = self.draft.encode();
        out.extend_from_slice(&self.signature);
        out
    }

    /// Decode one entry. The version byte decides which actions and signers
    /// exist: a v3 action (or a passkey signer) in a v2 entry, or a v2-only
    /// action in a v3 entry, does not decode — one byte string, one reading.
    pub fn decode(bytes: &[u8]) -> Result<Entry, ChainError> {
        let mut r = Reader::new(bytes);
        let version = r.u8()?;
        if version != VERSION && version != VERSION_3 {
            return Err(ChainError::Version(version));
        }
        let v3 = version == VERSION_3;
        let account = r.str16("account id", MAX_ID_LEN)?;
        let seq = r.u64()?;
        let prev = r.array()?;
        let created_ms = r.u64()?;
        let signer = match r.u8()? {
            0 => Signer::Account,
            1 => Signer::Device(r.str16("signer id", MAX_ID_LEN)?),
            2 => Signer::Recovery,
            3 if v3 => Signer::Passkey(r.str16("passkey slot", MAX_ID_LEN)?),
            other => {
                return Err(DecodeError::Unknown {
                    what: "signer",
                    value: other,
                }
                .into())
            }
        };
        let id = |r: &mut Reader<'_>, what: &'static str| r.str16(what, MAX_ID_LEN);
        let action = match (v3, r.u8()?) {
            (false, 1) => Action::Genesis {
                account_key: r.array()?,
                device: get_device(&mut r)?,
                recovery_key: get_recovery_key(&mut r)?,
            },
            (false, 2) => Action::AddDevice(get_device(&mut r)?),
            (false, 3) => Action::RemoveDevice(id(&mut r, "device id")?),
            (false, 4) => Action::AddMachine(MachineInfo {
                id: id(&mut r, "machine id")?,
                sign_key: r.array()?,
                dh_key: r.array()?,
            }),
            (false, 5) => Action::RemoveMachine(id(&mut r, "machine id")?),
            (false, 6) => Action::RecoveryJoin(get_device(&mut r)?),
            (true, 6) => Action::RecoveryJoin3(get_device3(&mut r)?),
            (_, 7) => Action::ApproveDevice(id(&mut r, "device id")?),
            (_, 8) => Action::ActivateRecovered(id(&mut r, "device id")?),
            (_, 9) => Action::SetRecoveryKey(get_recovery_key(&mut r)?),
            (_, 10) => Action::KeyEpochs(get_key_commits(&mut r)?),
            (true, 11) => Action::Genesis3 {
                account_key: r.array()?,
                device: get_device3(&mut r)?,
                recovery_key: get_recovery_key(&mut r)?,
            },
            (true, 12) => Action::AddDevice3(get_device3(&mut r)?),
            (true, 13) => Action::SetAdmin {
                id: id(&mut r, "device id")?,
                admin: get_bool(&mut r, "admin flag")?,
            },
            (true, 14) => Action::SetHost {
                id: id(&mut r, "device id")?,
                host: get_bool(&mut r, "host flag")?,
            },
            (true, 15) => Action::RemoveDevice3(id(&mut r, "device id")?),
            (true, 16) => Action::PasskeySlotSet(get_slot(&mut r)?),
            (true, 17) => Action::PasskeySlotRemove(id(&mut r, "passkey slot")?),
            (true, 18) => Action::PasskeyActivate(id(&mut r, "device id")?),
            (true, 19) => Action::SetAccept {
                host: id(&mut r, "device id")?,
                from: get_accept(&mut r)?,
            },
            (true, 20) => Action::RotateHostKey(get_rotation(&mut r)?),
            (true, 21) => Action::SetRenewalPolicy {
                always_assured: get_bool(&mut r, "renewal policy")?,
            },
            (true, 22) => get_pause(&mut r)?,
            (_, other) => {
                return Err(DecodeError::Unknown {
                    what: "chain action",
                    value: other,
                }
                .into())
            }
        };
        let signature = r.array()?;
        r.finish()?;
        Ok(Entry {
            draft: Draft {
                version,
                account,
                seq,
                prev,
                created_ms,
                signer,
                action,
            },
            signature,
        })
    }

    /// What the next entry's `prev` must be.
    pub fn hash(&self) -> [u8; 32] {
        let mut h = Sha256::new();
        h.update(HASH_LABEL);
        h.update(self.encode());
        h.finalize().into()
    }

    pub fn seq(&self) -> u64 {
        self.draft.seq
    }

    /// Whether this is a v3 entry.
    pub fn is_v3(&self) -> bool {
        self.draft.version == VERSION_3
    }

    pub(super) fn verify_with(&self, key: &[u8; 32]) -> bool {
        sig::verify(key, sig::CHAIN_ENTRY, &self.draft.encode(), &self.signature)
    }
}
