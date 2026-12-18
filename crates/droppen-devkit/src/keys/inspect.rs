//! Pure read-only chain inspection, keyring unwrap, and recovery-package verification helpers.

use std::collections::BTreeMap;

use droppen_proto::chain::{Action, ChainState};
use droppen_proto::wrap::{self, context, Purpose, SealContext, SealedKey, WrappedKey};
use zeroize::Zeroizing;

/// `KeyEpochs` entries for `user` and `machines` (as the web's `rotate`):
/// the user key with the first [`droppen_proto::chain::MAX_KEY_COMMITS`] machine
/// keys, the rest in entries of their own; none when there is nothing.
pub(crate) fn key_epochs(user: Option<droppen_proto::chain::KeyCommit>, machines: Vec<(String, droppen_proto::chain::KeyCommit)>) -> Vec<Action> {
    use droppen_proto::chain::{KeyCommits, MAX_KEY_COMMITS};
    if user.is_none() && machines.is_empty() {
        return Vec::new();
    }
    let mut chunks = machines.chunks(MAX_KEY_COMMITS);
    let mut out = vec![Action::KeyEpochs(KeyCommits {
        user,
        machines: chunks.next().map(<[_]>::to_vec).unwrap_or_default(),
    })];
    out.extend(chunks.map(|c| {
        Action::KeyEpochs(KeyCommits {
            user: None,
            machines: c.to_vec(),
        })
    }));
    out
}

/// Whether device `id` ever held the user key, by `chain`'s entries (as the
/// web's `heldUserKey`, review 1) — not by its flags now: it was ever an
/// admin (a v2 full device, a v3 admin, made one by `SetAdmin`) or came
/// back with the recovery words.
pub fn held_user_key(chain: &ChainState, id: &str) -> bool {
    chain.entries().iter().any(|e| match &e.draft.action {
        Action::Genesis { device, .. } | Action::AddDevice(device) => device.id == id && device.full,
        Action::Genesis3 { device, .. } | Action::AddDevice3(device) => device.id == id && device.flags.admin,
        Action::RecoveryJoin(device) => device.id == id,
        Action::RecoveryJoin3(device) => device.id == id,
        Action::SetAdmin { id: who, admin } => who == id && *admin,
        _ => false,
    })
}

/// Whether the newest user key is still one a device that no longer manages
/// the account held (as the web's `userKeyStale`): no `KeyEpochs` with a
/// user key since the chain's last removal of a device that ever held it
/// ([`held_user_key`]) or its last `SetAdmin false`. Nothing new is wrapped
/// under it: a batch that issues machine keys then carries a new user key.
pub fn user_key_stale(chain: &ChainState) -> bool {
    let entries = chain.entries();
    let lost = entries.iter().rposition(|e| match &e.draft.action {
        Action::RemoveDevice(id) | Action::RemoveDevice3(id) => held_user_key(chain, id),
        Action::SetAdmin { admin, .. } => !*admin,
        _ => false,
    });
    let Some(lost) = lost.filter(|&seq| seq > 0) else { return false };
    !entries[lost + 1..]
        .iter()
        .any(|e| matches!(&e.draft.action, Action::KeyEpochs(k) if k.user.is_some()))
}

/// The machine key epochs of `machine` that `entries` (the keyring, `(name,
/// blob)`) hold under a user key in `user_keys` — each exactly the key
/// `chain` committed for its epoch. Every copy is tried, whoever wrote it: a
/// current admin, or one demoted or removed since (the hub serves
/// them all, and cannot tell a good one from a bad one); the commitment, not
/// the writer, is what makes one the account's key.
pub fn open_machine_copies(
    chain: &ChainState,
    user_keys: &BTreeMap<u32, [u8; 32]>,
    machine: &str,
    entries: &[(String, Vec<u8>)],
) -> BTreeMap<u32, Zeroizing<[u8; 32]>> {
    let mut out = BTreeMap::new();
    for (name, blob) in entries {
        let parts: Vec<&str> = name.split('/').collect();
        // `mk/<machine>/<mk epoch>/<uk epoch>[/<writer>]`
        let (["mk", m, mk_epoch, uk_epoch] | ["mk", m, mk_epoch, uk_epoch, _]) = parts.as_slice() else {
            continue;
        };
        if *m != machine {
            continue;
        }
        let (Ok(mk_epoch), Ok(uk_epoch)) = (mk_epoch.parse::<u32>(), uk_epoch.parse::<u32>()) else {
            continue;
        };
        if out.contains_key(&mk_epoch) {
            continue;
        }
        let Some(uk) = user_keys.get(&uk_epoch) else { continue };
        let ctx = context::machine_key_under_user_key(chain.account(), machine, mk_epoch, uk_epoch);
        let Ok(wrapped) = WrappedKey::decode(blob) else { continue };
        if let Ok(mk) = wrap::unwrap_under(uk, &ctx, &wrapped) {
            if let (true, Ok(mk)) = (
                chain.check_machine_key(machine, mk_epoch, &mk).is_ok(),
                <[u8; 32]>::try_from(mk.as_slice()),
            ) {
                out.insert(mk_epoch, Zeroizing::new(mk));
            }
        }
    }
    out
}

/// A recovery package `name` (`rk/<epoch>/<sender>`, `rk/<epoch>/<sender>/<RSK
/// prefix>`, or today's `rk/<epoch>/<sender>/<RSK prefix>/<writer>`) opened
/// with `RK`'s keys: `(epoch, user key)`, or `None`.
///
/// Sealed by any device `chain` names — a current admin, or one demoted or
/// removed since — and exactly the user key the chain committed for
/// that epoch ([`ChainState::check_user_key`]). The commitment is what makes
/// it the account's key: a device removed since could seal only a key the
/// chain already names, never one of its own nor an epoch out of reach. And
/// a package sealed by an admin no longer current can be the only way back
/// in for its epoch (the hub keeps one per sender and epoch for that), so it
/// must open — as [`wrap::open_from_recovery`], which this parses the name for.
pub fn open_recovery_package(
    keys: &droppen_proto::chain::RecoveryKeys,
    chain: &ChainState,
    name: &str,
    blob: &[u8],
) -> Option<(u32, Zeroizing<Vec<u8>>)> {
    let parts: Vec<&str> = name.split('/').collect();
    let (epoch, sender) = match parts.as_slice() {
        ["rk", epoch, sender] | ["rk", epoch, sender, _] | ["rk", epoch, sender, _, _] => (*epoch, *sender),
        _ => return None,
    };
    let epoch = epoch.parse::<u32>().ok()?;
    let ctx = SealContext {
        purpose: Purpose::UserKey,
        account: chain.account().to_string(),
        sender: sender.into(),
        recipient: wrap::RECOVERY_RECIPIENT.into(),
        epoch,
    };
    let sealed = SealedKey::decode(blob).ok()?;
    let key = wrap::open_from_recovery(keys, chain, &ctx, &sealed).ok()?;
    Some((epoch, key))
}
