//! Allowlisted browser/phone label parsing, device-name trust checks, and
//! refreshing cached non-host device labels from `/v1/me`.

use std::collections::BTreeMap;
use std::sync::Mutex;

use droppen_proto::chain::{Action, ChainState, DeviceStatus, Signer};

const UA_DEVICES: &[&str] = &["iPhone", "iPad", "Mac", "Windows", "Android", "Linux", "ChromeOS"];
const UA_BROWSERS: &[&str] = &["Safari", "Chrome", "Firefox", "Edge", "Opera", "Samsung Internet"];
const UA_SEPARATOR: &str = " · ";
const MAX_DEVICE_NAMES: usize = 256;

/// `label` when it is one a hub may send for a browser or phone — a device,
/// a browser, or both, of the fixed allowlist — else `None`.
pub fn ua_label_of(label: &str) -> Option<&str> {
    let mut parts = label.split(UA_SEPARATOR);
    let first = parts.next()?;
    match (parts.next(), parts.next()) {
        (None, _) if UA_DEVICES.contains(&first) || UA_BROWSERS.contains(&first) => Some(label),
        (Some(second), None) if UA_DEVICES.contains(&first) && UA_BROWSERS.contains(&second) => Some(label),
        _ => None,
    }
}

/// Whether `id` is a chain-verified, transitively trusted device that may show
/// a display name or allowlisted UA label in security notices.
///
/// Traces the approval / addition chain back to the genesis device
/// (`added_seq == 0`):
/// - off-chain and `Pending` devices return `false`;
/// - recovery/passkey joiners require a device-signed [`Action::ApproveDevice`]
///   entry whose signer is itself trusted (never self-activated or unapproved);
/// - normally added devices (`added_seq > 0`) require the adding device
///   (`AddDevice` / `AddDevice3` / `AddMachine`) to itself be trusted.
pub fn device_may_be_named(chain: &ChainState, id: &str) -> bool {
    let mut visiting = Vec::new();
    device_is_trusted(chain, id, &mut visiting)
}

fn device_is_trusted<'a>(chain: &'a ChainState, id: &'a str, visiting: &mut Vec<&'a str>) -> bool {
    if visiting.contains(&id) {
        return false;
    }
    let Some(rec) = chain.device_record(id) else {
        return false;
    };
    if matches!(rec.status, DeviceStatus::Pending { .. }) {
        return false;
    }
    visiting.push(id);
    if rec.via_recovery || rec.via_passkey.is_some() {
        let Some(seq) = rec.activated_seq.and_then(|s| usize::try_from(s).ok()) else {
            return false;
        };
        let Some(entry) = chain.entries().get(seq) else {
            return false;
        };
        let Signer::Device(approver) = &entry.draft.signer else {
            return false;
        };
        if !matches!(&entry.draft.action, Action::ApproveDevice(target) if target == id) {
            return false;
        }
        return device_is_trusted(chain, approver, visiting);
    }
    if rec.added_seq == 0 {
        return true;
    }
    let Some(seq) = usize::try_from(rec.added_seq).ok() else {
        return false;
    };
    let Some(entry) = chain.entries().get(seq) else {
        return false;
    };
    let Signer::Device(adder) = &entry.draft.signer else {
        return false;
    };
    let adds_this = match &entry.draft.action {
        Action::AddDevice(d) => d.id == id,
        Action::AddMachine(m) => m.id == id,
        Action::AddDevice3(d) => d.id == id,
        _ => false,
    };
    if !adds_this {
        return false;
    }
    device_is_trusted(chain, adder, visiting)
}

/// Rebuild the non-host (`d-…`) slice of `store` from the latest `/v1/me`
/// `devices` array while keeping cached host (`m-…`) names intact (including
/// hosts whose AI role was stopped via `SetHost { host: false }`, tracked by
/// `ran_ai`).
///
/// Off-chain, `Pending`, and untrusted recovery/passkey devices are skipped.
/// Active browsers are inserted before removed ones so the cap
/// (`MAX_DEVICE_NAMES`) never wedges on stale removed rows.
pub(crate) fn refresh_me_device_names(store: &Mutex<BTreeMap<String, String>>, chain: &ChainState, devices: &[serde_json::Value]) {
    let mut active = Vec::new();
    let mut removed = Vec::new();
    for d in devices {
        let Some(id) = d["id"].as_str() else { continue };
        let Some(label) = d["ua_label"].as_str().and_then(ua_label_of) else { continue };
        let Some(rec) = chain.device_record(id) else { continue };
        if rec.host || rec.ran_ai || !device_may_be_named(chain, id) {
            continue;
        }
        if rec.is_active() {
            active.push((id.to_string(), label.to_string()));
        } else {
            removed.push((id.to_string(), label.to_string()));
        }
    }
    let mut names = store.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    names.retain(|id, _| chain.device_record(id).is_some_and(|r| r.host || r.ran_ai));
    for (id, label) in active.into_iter().chain(removed).take(MAX_DEVICE_NAMES) {
        names.insert(id, label);
    }
}
