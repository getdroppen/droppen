use std::collections::BTreeMap;
use std::sync::Arc;

use droppen_aggregator::controller::device_may_be_named;
use droppen_proto::chain::{Action, ChainState, Entry, Signer};
use droppen_proto::wire::agent::AgentToHub;
use tokio::sync::mpsc;

use super::hub::WireText;
use super::state::MAX_ALARM_TEXT;
use super::Shared;
use droppen_base::time::now_ms_u64;

/// Maximum characters kept for a device display name in security notices
/// (matches the rename endpoint limit in `local.rs`).
const MAX_ALERT_NAME_CHARS: usize = 64;

fn is_unsafe_notice_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{061C}'
                | '\u{200E}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
                | '\u{FEFF}'
        )
}

/// Strip control characters and Unicode bidi control characters, trim, and cap
/// to [`MAX_ALERT_NAME_CHARS`] characters so untrusted display names cannot
/// inject terminal escapes, newlines, or bidi reordering into pushes or CLI output.
pub(crate) fn sanitize_device_name(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|c| !is_unsafe_notice_char(*c))
        .collect::<String>()
        .trim()
        .chars()
        .take(MAX_ALERT_NAME_CHARS)
        .collect();
    let trimmed = cleaned.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Format `id` for an account-change notice: `Name (id)` when a verified name
/// is known, else the full device id without truncation or empty parentheses.
pub(crate) fn format_device(id: &str, names: &BTreeMap<String, String>) -> String {
    match names.get(id).and_then(|s| sanitize_device_name(s)).filter(|s| s != id) {
        Some(name) => format!("{name} ({id})"),
        None => id.to_string(),
    }
}

/// Snapshot the device names this agent knows right now:
/// - browser/phone `ua_label`s cached by the aggregator's `/v1/me` poll;
/// - other hosts' `displayName`s from `LiveCopies` (cached so removed hosts keep
///   their last known name);
/// - this machine's own `display_name` (falling back to hostname).
///
/// Names are sanitized (control and bidi chars stripped, capped at 64 chars).
/// Only chain-verified trusted devices pass [`device_may_be_named`]: off-chain,
/// `Pending`, and unapproved recovery/passkey devices are excluded (anti-spoofing).
pub(crate) fn collect_device_names(shared: &Shared) -> BTreeMap<String, String> {
    let mut names = {
        let mut cached = shared.device_names.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(live) = &shared.live {
            let dir = live.dir();
            for host in dir.borrow().iter() {
                if let Some(name) = host.name.as_deref().and_then(sanitize_device_name).filter(|s| s != &host.id) {
                    cached.insert(host.id.clone(), name);
                }
            }
        }
        cached.clone()
    };
    let st = shared.state.lock().expect("agent state");
    let own_name = st
        .display_name
        .as_deref()
        .and_then(sanitize_device_name)
        .or_else(|| sanitize_device_name(&droppen_http::hostname()));
    if let Some(own_name) = own_name.filter(|n| n != &st.machine) {
        names.insert(st.machine.clone(), own_name);
    }
    if let Some(chain) = st.chain.as_ref() {
        names.retain(|id, _| device_may_be_named(chain, id));
    } else {
        names.retain(|id, _| id == &st.machine);
    }
    names
}

/// Format this machine itself for removal/status notifications (`Name (m-…)` or `m-…`).
pub(crate) fn format_own_device(shared: &Shared) -> String {
    let names = collect_device_names(shared);
    let me = shared.state.lock().expect("agent state").machine.clone();
    format_device(&me, &names)
}


/// What an entry changes about who is in the account, in words, if anything:
/// every addition, removal, recovery join and activation, approval and change
/// of recovery words — an alert replaces the day of distrust after a removal,
/// and a self-activation with the recovery words is the moment a recovered
/// device starts to count — and new key epochs committed on their own, not as
/// part of a removal's rotation or a machine's enrollment (`prev`: the entry
/// before it): a full device must not be able to commit key epochs without
/// anybody hearing of it.
///
/// Chain v3 (`docs/local-aggregator.md` §3.2 "告警"): every device added (its
/// flags in words), every grant of admin, every new host or host restarting,
/// every passkey slot, passkey join and activation, every change to whom a
/// host accepts control from — alerted from this agent's own chain, so a hub
/// cannot hold any of it back. A host renewing its identity key
/// (`docs/host-identity-rotation.md` §3.4 "告警") is a note with the new
/// fingerprint, as the device list shows it.
#[cfg(test)]
pub(crate) fn account_change(entry: &Entry, prev: Option<&Entry>) -> Option<String> {
    account_change_in(entry, prev, None)
}

/// Format an account-change alert for `entry`, with what an ending renewal
/// pause marker names (`paused`, from this agent's chain: [`pause_notice_edges`]):
/// its start's removals, and for a completion only the control that comes back.
#[cfg(test)]
pub(crate) fn account_change_in(entry: &Entry, prev: Option<&Entry>, paused: Option<&[(String, Vec<String>)]>) -> Option<String> {
    account_change_with_names(entry, prev, paused, &BTreeMap::new())
}

/// Format an account-change alert for `entry`, with what an ending renewal
/// pause marker names (`paused`, from this agent's chain: [`pause_notice_edges`]):
/// its start's removals, and for a completion only the control that comes back.
/// Known trusted devices are formatted as `Name (id)`, while join and
/// self-activation subjects stay bare ids (anti-spoofing) and unknown devices
/// fall back to the full id. If adding names pushes the text over
/// [`MAX_ALARM_TEXT`], this notice falls back to bare ids so pushed and stored
/// texts stay identical without mid-sentence truncation.
pub(crate) fn account_change_with_names(
    entry: &Entry,
    prev: Option<&Entry>,
    paused: Option<&[(String, Vec<String>)]>,
    names: &BTreeMap<String, String>,
) -> Option<String> {
    let text = format_account_change(entry, prev, paused, names)?;
    if !names.is_empty() && text.chars().count() > MAX_ALARM_TEXT {
        return format_account_change(entry, prev, paused, &BTreeMap::new());
    }
    Some(text)
}

fn format_account_change(
    entry: &Entry,
    prev: Option<&Entry>,
    paused: Option<&[(String, Vec<String>)]>,
    names: &BTreeMap<String, String>,
) -> Option<String> {
    let dev = |id: &str| format_device(id, names);
    let signer = match &entry.draft.signer {
        Signer::Device(id) => dev(id),
        Signer::Recovery => "the recovery words".into(),
        Signer::Account => "the account key".into(),
        Signer::Passkey(slot) => format!("passkey slot {slot}"),
    };
    let flags = |f: droppen_proto::chain::Flags| match (f.host, f.admin) {
        (true, true) => "runs AI, can manage the account",
        (true, false) => "runs AI",
        (false, true) => "can manage the account",
        (false, false) => "can control devices that accept it",
    };
    let v3 = entry.is_v3();
    Some(match &entry.draft.action {
        // Pending joins never show a self-reported UA label (anti-spoofing).
        Action::AddDevice3(d) if matches!(entry.draft.signer, Signer::Passkey(_)) => {
            format!("device {} is joining with {signer}: approve it on an admin device, or remove it", d.id)
        }
        Action::AddDevice3(d) => format!("device {} ({}) was added by {signer}", dev(&d.id), flags(d.flags)),
        Action::RecoveryJoin3(d) => format!("device {} ({}) is coming back with the recovery words", d.id, flags(d.flags)),
        Action::RemoveDevice3(id) => format!("device {} was removed by {signer}", dev(id)),
        Action::SetAdmin { id, admin: true } => format!("device {} can now manage the account (granted by {signer})", dev(id)),
        Action::SetAdmin { id, admin: false } => format!("device {} can no longer manage the account ({signer})", dev(id)),
        Action::SetHost { id, host: true } => format!("device {} runs AI again (set by {signer})", dev(id)),
        Action::SetHost { id, host: false } => format!("device {} no longer runs AI ({signer})", dev(id)),
        Action::PasskeySlotSet(s) => format!("a passkey can now unlock new devices (slot {}, set by {signer})", s.slot),
        Action::PasskeySlotRemove(slot) => format!("passkey slot {slot} was removed by {signer}"),
        // Self-activation via passkey never shows a self-reported UA label (anti-spoofing).
        Action::PasskeyActivate(id) => format!("device {id} activated itself with its passkey"),
        Action::SetAccept { host, from } => {
            let whom = match from {
                droppen_proto::chain::Accept::Admins => "admin devices only".to_string(),
                droppen_proto::chain::Accept::All => "every device of the account".to_string(),
                droppen_proto::chain::Accept::Devices(ids) => {
                    let list = ids.iter().map(|id| dev(id)).collect::<Vec<_>>().join(", ");
                    format!("admin devices and {list}")
                }
            };
            format!("{} now accepts control from {whom} (set by {signer})", dev(host))
        }
        Action::RotateHostKey(r) => format!(
            "device {} renewed its identity key{} (new fingerprint {}, written by {signer})",
            dev(&r.host),
            if r.assurance == droppen_proto::chain::Assurance::OnDevice {
                ", confirmed on the device"
            } else {
                ""
            },
            droppen_proto::identity::device_fingerprint_text(&r.sign_key, &r.dh_key)
        ),
        Action::SetRenewalPolicy { always_assured: true } => {
            format!("identity key renewals must now be confirmed on the device (set by {signer})")
        }
        Action::SetRenewalPolicy { always_assured: false } => format!("identity key renewals may now be automatic (set by {signer})"),
        Action::RenewalPause { phase, removals, .. } => {
            // §3.4 rule 10: "control by {ids} over {host}", per host.
            let edges = |removals: &[(String, Vec<String>)]| {
                if removals.is_empty() {
                    "the paused devices".to_string()
                } else {
                    removals
                        .iter()
                        .map(|(host, ids)| {
                            let list = ids.iter().map(|id| dev(id)).collect::<Vec<_>>().join(", ");
                            format!("{list} over {}", dev(host))
                        })
                        .collect::<Vec<_>>()
                        .join("; ")
                }
            };
            match phase {
                droppen_proto::chain::PausePhase::Start => {
                    format!("control by {} is paused while identity keys are renewed (by {signer})", edges(removals))
                }
                droppen_proto::chain::PausePhase::Completed if paused.is_some_and(|p| p.is_empty()) => {
                    format!("a renewal pause was completed; none of the control it paused comes back (by {signer})")
                }
                droppen_proto::chain::PausePhase::Completed => format!("control by {} resumes (by {signer})", edges(paused.unwrap_or(&[]))),
                droppen_proto::chain::PausePhase::Cancelled => {
                    format!("the pause of control by {} was ended (by {signer})", edges(paused.unwrap_or(&[])))
                }
            }
        }
        Action::ApproveDevice(id) if v3 => format!("device {} was approved by {signer}", dev(id)),
        Action::AddDevice(d) => format!("device {} was added by {signer}", dev(&d.id)),
        Action::RemoveDevice(id) => format!("device {} was removed by {signer}", dev(id)),
        Action::AddMachine(m) => format!("device {} (runs AI) was added by {signer}", dev(&m.id)),
        Action::RemoveMachine(id) => format!("device {} (runs AI) was removed by {signer}", dev(id)),
        Action::RecoveryJoin(d) => format!("device {} is coming back with the recovery words", d.id),
        // Self-activation via recovery words never shows a self-reported UA label (anti-spoofing).
        Action::ActivateRecovered(id) => format!("device {id} activated itself with the recovery words"),
        Action::ApproveDevice(id) => format!("device {}, back with the recovery words, was approved by {signer}", dev(id)),
        Action::SetRecoveryKey(Some(_)) => format!("the recovery words were replaced by {signer}"),
        Action::SetRecoveryKey(None) => format!("the recovery words were turned off by {signer}"),
        Action::KeyEpochs(k) if !part_of_a_batch(entry, prev) => {
            let user = k.user.map(|c| format!("user key epoch {}", c.epoch));
            let machines = (!k.machines.is_empty()).then(|| format!("{} content key epoch(s)", k.machines.len()));
            let what: Vec<String> = user.into_iter().chain(machines).collect();
            format!("new keys were committed by {signer}: {}", what.join(" and "))
        }
        _ => return None,
    })
}

/// Whether a key-epoch entry follows, from the same signer, the entry its
/// batch is for, so that entry's alert covers it — and only for what that
/// entry needs:
///
/// - after a removal, the rotation it calls for (user key and hosts' keys);
/// - after a host joins (`AddMachine`, `AddDevice3{host}`), starts running
///   AI again (`SetHost true`) or renews its identity key (`RotateHostKey`),
///   exactly that host's own next machine key epoch: one commitment, for that
///   host, and no user key.
///
/// Anything else is its own alert: a user-key rotation
/// after adding a plain device, a key epoch entry that also commits other
/// hosts' keys or a user key next to a new host's, or key epochs after key
/// epochs: the cover never chains from one to the next.
pub(crate) fn part_of_a_batch(entry: &Entry, prev: Option<&Entry>) -> bool {
    let Action::KeyEpochs(keys) = &entry.draft.action else { return false };
    let Some(prev) = prev.filter(|p| p.draft.signer == entry.draft.signer) else {
        return false;
    };
    let only_the_hosts_own = |host: &str| keys.user.is_none() && matches!(keys.machines.as_slice(), [(id, _)] if id == host);
    match &prev.draft.action {
        Action::RemoveDevice(_) | Action::RemoveMachine(_) | Action::RemoveDevice3(_) => true,
        Action::AddMachine(m) => only_the_hosts_own(&m.id),
        Action::AddDevice3(d) if d.flags.host => only_the_hosts_own(&d.id),
        Action::SetHost { id, host: true } => only_the_hosts_own(id),
        Action::RotateHostKey(r) => only_the_hosts_own(&r.host),
        _ => false,
    }
}

/// What the notice of renewal pause marker `entry` names, from `chain` (the
/// marker applied): an ending marker names no removals, so its start's — and
/// "resumes" only the control that comes back, never an edge the base has
/// since dropped (a hand `SetAccept`, a removal, a host that stopped hosting)
/// or another open pause still holds. `None` for anything else.
pub(crate) fn pause_notice_edges(chain: &ChainState, entry: &Entry) -> Option<Vec<(String, Vec<String>)>> {
    let Action::RenewalPause { op, phase, .. } = &entry.draft.action else {
        return None;
    };
    let removals = chain.pause(op)?.removals.clone();
    if *phase != droppen_proto::chain::PausePhase::Completed {
        return Some(removals);
    }
    Some(
        removals
            .into_iter()
            .filter_map(|(host, ids)| {
                let ids: Vec<String> = ids.into_iter().filter(|id| chain.may_control(id, &host).is_ok()).collect();
                (!ids.is_empty()).then_some((host, ids))
            })
            .collect(),
    )
}

/// Raise every change to who is in the account that `entries` make.
pub(crate) fn alert_account_changes(shared: &Arc<Shared>, entries: &[Entry]) {
    let prevs: Vec<Option<Entry>> = {
        let st = shared.state.lock().expect("agent state");
        entries
            .iter()
            .map(|e| {
                let seq = usize::try_from(e.seq()).ok()?.checked_sub(1)?;
                st.chain.as_ref()?.entries().get(seq).cloned()
            })
            .collect()
    };
    // An ending renewal pause marker names no removals: its start did.
    let paused: Vec<Option<Vec<(String, Vec<String>)>>> = {
        let st = shared.state.lock().expect("agent state");
        entries.iter().map(|e| pause_notice_edges(st.chain.as_ref()?, e)).collect()
    };
    let me = shared.state.lock().expect("agent state").machine.clone();
    let names = collect_device_names(shared);
    let mut noted = false;
    for ((entry, prev), paused) in entries.iter().zip(&prevs).zip(&paused) {
        // This machine's own addition is its enrollment completing, not news to it.
        if matches!(&entry.draft.action, Action::AddMachine(m) if m.id == me) || matches!(&entry.draft.action, Action::AddDevice3(d) if d.id == me) {
            continue;
        }
        let Some(what) = account_change_with_names(entry, prev.as_ref(), paused.as_deref(), &names) else { continue };
        tracing::warn!(seq = entry.seq(), "account change: {what}");
        // Kept, and published in the encrypted status stream: every device
        // reads what this machine saw change in the account.
        shared.state.lock().expect("agent state").note_change(now_ms_u64(), &what);
        noted = true;
        shared.host.account_change(Arc::new(shared.paths.clone()), "Droppen: account change".into(), what);
    }
    if noted {
        shared.save();
        let changes = shared.state.lock().expect("agent state").changes.clone();
        shared.sync.send(super::streams::Event::Changes(changes));
    }
}

/// An alarm every device must hear about: logged, kept in the state (and so
/// in the encrypted status stream and `/rh/info`, which every device of the
/// account reads), and pushed (Web Push and Bark): logged every time, pushed
/// at most hourly — a fork served on every reconnect must be said once an
/// hour, not once a reconnect.
pub(crate) fn raise_alarm(shared: &Arc<Shared>, what: String) {
    tracing::error!("ALARM: {what}");
    let alarms = {
        let mut st = shared.state.lock().expect("agent state");
        if !st.note_alarm(now_ms_u64(), &what) {
            return;
        }
        st.alarms.clone()
    };
    shared.save();
    shared.sync.send(super::streams::Event::Alarms(alarms));
    shared.host.account_change(Arc::new(shared.paths.clone()), "Droppen: device chain alarm".into(), what);
}

/// The hub sends each entry once a connection: an activation held back as too
/// early is asked for again (with what follows it) once this agent's own day
/// since the join has passed.
pub(crate) fn ask_again_for_held(shared: &Arc<Shared>, text: &mpsc::UnboundedSender<String>) {
    let due = {
        let mut held = shared.held_until.lock().expect("held");
        match *held {
            Some(at) if at <= now_ms_u64() => held.take().is_some(),
            _ => false,
        }
    };
    if due {
        let from = shared.state.lock().expect("agent state").seq().map_or(0, |s| s + 1);
        tracing::info!(from, "asking the hub again for the chain a held-back activation stopped");
        let _ = text.send(AgentToHub::ChainSub { from }.text());
    }
}

