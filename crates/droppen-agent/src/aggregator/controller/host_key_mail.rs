//! Judging incoming host-key mail against the verified chain, computing
//! missing host-key epochs, and scheduling key requests to admins.

use std::time::Duration;

use droppen_proto::chain::{ChainError, ChainState};
use droppen_proto::wrap::{self, HostKeyContext, WrapError};

use super::Timing;
use crate::aggregator::hub::Mail;
use crate::aggregator::keys::HostKeys;

/// What to do with one mail. Its `Debug` never prints a key (security
/// review of S1-4, N5).
#[derive(Clone, PartialEq, Eq)]
pub enum Verdict {
    /// A host key, opened and checked: keep it, then acknowledge.
    Keep {
        /// The host whose key it is.
        host: String,
        /// Its epoch.
        epoch: u32,
        /// The key.
        key: zeroize::Zeroizing<Vec<u8>>,
    },
    /// Acknowledge it unread (or refused for good).
    Drop(&'static str),
    /// The chain may be behind it: leave it for now.
    Later,
}

impl std::fmt::Debug for Verdict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Verdict::Keep { host, epoch, .. } => f
                .debug_struct("Keep")
                .field("host", host)
                .field("epoch", epoch)
                .field("key", &"[redacted]")
                .finish(),
            Verdict::Drop(why) => f.debug_tuple("Drop").field(why).finish(),
            Verdict::Later => f.write_str("Later"),
        }
    }
}

/// Judge one mail against the chain (pure, for tests): a host key (purpose 5)
/// from a current admin, to `me`, of a host that accepts `me`'s control,
/// exactly as the chain committed it — else dropped, or left for later when
/// the chain may simply be behind it.
pub fn judge(chain: &ChainState, account: &str, me: &str, recipient: &droppen_proto::keys::DhKeypair, mail: &Mail) -> Verdict {
    if mail.purpose != wrap::MAIL_HOST_KEY {
        return Verdict::Drop("not a host key: this device manages nothing");
    }
    let Ok((host, sealed)) = wrap::decode_host_key_mail(&mail.sealed) else {
        return Verdict::Drop("a host key that does not decode");
    };
    if chain.may_control(me, &host).is_err() {
        // Not (or no longer) a host that accepts this device: none of its business (D2).
        if chain.device_record(&host).is_none() {
            return Verdict::Later;
        }
        return Verdict::Drop("a host that does not accept this device's control");
    }
    let ctx = HostKeyContext {
        account: account.to_string(),
        sender: mail.sender.clone(),
        recipient: me.to_string(),
        host: host.clone(),
        epoch: mail.epoch,
    };
    match wrap::open_host_key(recipient, me, chain, &ctx, &sealed) {
        Ok(key) => Verdict::Keep {
            host,
            epoch: mail.epoch,
            key,
        },
        // An epoch the chain has not committed yet, or a sender it does not
        // know yet: the hub delivers mail before the chain catches up.
        Err(WrapError::Uncommitted(ChainError::UncommittedKey { .. })) if mail.epoch >= chain.machine_key_epochs(&host) => Verdict::Later,
        Err(WrapError::UnknownSender(_)) if chain.device_record(&mail.sender).is_none() => Verdict::Later,
        Err(_) => Verdict::Drop("a host key that does not open as the chain committed it"),
    }
}

/// The hosts that accept `me`'s control, and the newest committed epoch of
/// each that `keys` lacks.
pub fn gaps(chain: &ChainState, me: &str, keys: &HostKeys) -> Vec<(String, u32)> {
    chain
        .hosts_admitting(me)
        .filter_map(|h| {
            let latest = chain.latest_machine_epoch(&h.info.id)?;
            (!keys.has(&h.info.id, latest)).then(|| (h.info.id.clone(), latest))
        })
        .collect()
}

/// The name of a gap (`host/epoch,…`, in host order): a request backs off
/// for as long as it is the same.
pub fn gap_name(gaps: &[(String, u32)]) -> String {
    gaps.iter().map(|(h, e)| format!("{h}/{e}")).collect::<Vec<_>>().join(",")
}

/// Whether to ask the admins about `gap` now (`Some(n)`: the n-th request in
/// a row about it), given since when (ms) a key has been missing and the last
/// request `(at, gap, tries)`. Pure, for tests: missing for
/// [`Timing::ask_after`] first (the admin's own delivery comes first); then
/// at once for a gap never asked about — but never sooner than the first
/// backoff step after any request — and for the same gap only after the step
/// its count says.
pub fn ask_due(now: u64, since: u64, last: (Option<u64>, &str, u32), gap: &str, timing: &Timing) -> Option<u32> {
    let ms = |d: Duration| d.as_millis() as u64;
    if now.saturating_sub(since) < ms(timing.ask_after) {
        return None;
    }
    let (at, asked_gap, tries) = last;
    let tries = if asked_gap == gap { tries } else { 0 };
    let wait = match tries {
        0 => ms(timing.ask_backoff[0]),
        n => ms(timing.ask_backoff[(n as usize - 1).min(timing.ask_backoff.len() - 1)]),
    };
    // A clock that went back counts as long ago.
    let elapsed = at.map(|a| now.checked_sub(a).unwrap_or(u64::MAX));
    if elapsed.is_some_and(|e| e < wait) {
        return None;
    }
    Some(tries + 1)
}
