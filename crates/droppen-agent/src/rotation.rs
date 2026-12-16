//! Renewing this device's identity key on request
//! (`docs/host-identity-rotation.md` §3.2–§3.7, §5.6).
//!
//! - **The request** — `POST /rh/rotate {nonce, eph, chainSeq, chainHead,
//!   assurance}` over an end-to-end channel ([`rotate`]): a Posture route
//!   (an admin, with a view of the account vouched for within twelve hours —
//!   checked by the bridge and again here), for a device that is a current
//!   host of its own chain with the keys it runs with, about a chain view
//!   that is on that chain (409 `not_on_chain` otherwise: the page syncs and
//!   asks again). A new seed is staged beside the one in use
//!   (`machine-key.next-<nonce>.json`, [`super::FileSeedStore::stage`]); the seed
//!   in use is never touched. The answer: both keys' signatures over the
//!   proof ([`droppen_proto::chain::host_rotate_body`]) and the DH confirmation
//!   MAC. The same nonce gets the same answer. A new nonce adds a staging:
//!   every staging the hub took is kept until it expires (at most
//!   [`MAX_STAGINGS`]) — a page whose answer was lost asks again, and the hub
//!   may still commit the first. One it refused is forgotten at once; one it
//!   did not answer in time is kept, unshown, for the attempt's ten minutes
//!   ([`ATTEMPT_MS`]), and becomes one it took if its answer comes late.
//! - **The staging** — the proof goes to the hub as `rotation_stage` on this
//!   agent's own hub connection, signed in with the old key, and only on a
//!   connection whose `welcome` offered `rotate/1` (an older hub closes on a
//!   message it does not know: 409 `hub_not_ready` then, and nothing is
//!   staged). The hub's `rotation_staged` / `rotation_refused` is waited for
//!   [`STAGE_WAIT`] at most.
//! - **The window** — every sign-in with the old key while the hub holds the
//!   staging is asked `rotation_pending`: this agent answers with the new
//!   key's `rotation_ack` over that connection's own challenge nonce, or
//!   `rotation_unknown` when it does not hold the key asked about
//!   ([`on_pending`]). Whoever else holds the old key cannot answer.
//! - **Promotion** — once its chain renews this device to exactly one staged
//!   seed's keys (the entry, or a hub closing with 4005, which makes it sign
//!   in with the staged keys and read the chain), it signs in with that key,
//!   sees the entry on the chain it verified, renames that staged seed into
//!   place (the others go), and restarts its link — relays, control end and
//!   the streams' writer with it — in this process ([`promote`]), which then
//!   renews the push keys too (a new VAPID keypair, every subscription
//!   forgotten). AI sessions and terminals do not notice. A lying hub cannot
//!   make it give up its seed: only its own verified chain promotes.
//! - **Crash safety** — at start, staged seeds sign in first (the one the
//!   chain names, then the newest); a hub that takes none of them — its
//!   `denied`, nothing else: `unavailable` is its own trouble, retried —
//!   gets the old one, never once a renewal is committed. Every step leaves
//!   one of: the old seed (alone or with staged ones); the new seed (at worst
//!   with staged ones never used). Every rename is flushed (`sync_dir`).
//! - **Expiry** — a staging no renewal should take any more (its day over
//!   before the old key signed in again, or more than [`MAX_STAGINGS`]) is
//!   set aside (`machine-key.expired-<nonce>.json`), never deleted: never
//!   tried at sign-in, and taken back and promoted if the verified chain
//!   names it after all ([`AgentFiles::set_aside_expired_stagings`]).
//! - **Replaced elsewhere** — a verified entry on its own chain renewing
//!   this device's id to keys it did not stage (waiting or set aside): this
//!   computer came back from a backup made before a renewal, or another copy
//!   of its old key renewed it. A `foreign_rotation` alarm (logged, in the
//!   status stream every device reads, pushed with Bark), a dispute
//!   statement the retired key signs over that renewal, kept and delivered
//!   to the hub until it takes it ([`super::dispute`]), and the link stops;
//!   the old seed stays ([`Verdict::Foreign`])
//!   until a person adds this device again under a new identity
//!   ([`re_enroll_fresh`]); every sign-up after it uses a fresh seed
//!   ([`identity_for_enrolling`]). Its own renewal (to a key it staged) is
//!   never taken for it, nor one a staged file that does not read may hold
//!   ([`Verdict::Unreadable`]). A hub refusing the key as `rotated` is not
//!   evidence of it: the agent reads the chain the hub then serves, and
//!   without a verified renewal it only waits and retries (`refused`).
//! - **High assurance** — a renewal with `assurance: 1` shows its code
//!   ([`droppen_proto::chain::rotate_sas`]) on this device for [`CODE_FOR_MS`]:
//!   the local settings (`GET /api/cloud` `link.rotation`) and
//!   `droppen agent status` ([`AgentFiles::rotation_status`]).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use droppen_proto::chain::{self, Assurance};
use droppen_proto::identity::MachineIdentity;
use droppen_proto::sig;
use droppen_proto::wire::agent::AgentToHub;
use rand::RngCore;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, oneshot};
use zeroize::Zeroizing;

use super::answers::{AnswerBody, NotOnChain, Refused, RefusedWithReason, Rotated};
use super::hub::WireText;
use super::link::Shared;
use super::state::AgentState;
use super::{bridge, dispute, fingerprint, link, load_or_create, sync_dir};
use super::{AgentFiles, FileSeedStore, StagedSeed};
use droppen_base::text::{hex, unhex32};
use droppen_base::time::now_ms_u64;
use droppen_instance::paths::Paths;

mod enroll;
mod protocol;
mod verdict;

pub(super) use enroll::promote;
#[cfg(test)]
pub(super) use enroll::BETWEEN_SAVE_AND_SWAP;
#[cfg(test)]
use enroll::CRASH_AFTER_ARCHIVE;
pub use enroll::{finish_re_enroll, identity_for_enrolling, re_enroll_fresh, Status};
pub(super) use protocol::device_role_may_sign_in_at;
pub(super) use protocol::{late_answer, on_chain, on_pending, rotate};
#[cfg(test)]
use protocol::{log_code, make_room};
pub use protocol::{renewed_away, STAGED_KEY_UNREADABLE};
#[cfg(test)]
use verdict::kept_stagings;
pub(crate) use verdict::named;
use verdict::{expiry, restore_named};
pub(super) use verdict::{identities, named_keys};
pub use verdict::{verdict, Verdict, FOREIGN_RENEWED_ELSEWHERE, REFUSED_ROTATED, REPLACED_ELSEWHERE, UNREADABLE_REASON};

/// How long `POST /rh/rotate` waits for the hub to stage the proof.
#[cfg(not(test))]
pub const STAGE_WAIT: Duration = Duration::from_secs(10);
/// [`STAGE_WAIT`] in tests.
#[cfg(test)]
pub const STAGE_WAIT: Duration = Duration::from_secs(1);
/// How long a high-assurance renewal's code is shown (§3.7).
pub const CODE_FOR_MS: u64 = 10 * 60 * 1000;
/// How long `link.rotation` says a renewal just happened.
pub const RENEWED_SHOWN_MS: u64 = 24 * 60 * 60 * 1000;
/// How long a staging the hub took may still be committed: the hub expires
/// it a day after it staged it (the hub's `drop_expired`).
pub const STAGED_FOR_MS: u64 = 24 * 60 * 60 * 1000;
/// At most this many stagings the hub took are kept at once; one more drops
/// the oldest. A page whose answer was lost asks again with a new nonce, and
/// the hub may still commit the earlier staging: each one it took stays
/// until it expires, so that renewal is this device's, never "elsewhere".
pub const MAX_STAGINGS: usize = 4;
/// How long an attempt the page registered on the hub lives:
/// a staging the hub did not answer within [`STAGE_WAIT`] is kept — unshown —
/// this long from when it was made, in case the hub staged it after all.
pub const ATTEMPT_MS: u64 = 10 * 60 * 1000;
/// How long a connection signed in with the staged key waits for the chain
/// to name it before it signs in with the old key again.
#[cfg(not(test))]
pub const NEW_KEY_GRACE: Duration = Duration::from_secs(20);
/// [`NEW_KEY_GRACE`] in tests.
#[cfg(test)]
pub const NEW_KEY_GRACE: Duration = Duration::from_secs(2);

/// What restarts the link in this process — the server's `cloud::control::Control`
/// — once a renewed key is in place.
pub type Restart = Arc<dyn Fn() + Send + Sync>;

/// A [`Restart`] that does nothing (a link no control runs: tests).
pub fn no_restart() -> Restart {
    Arc::new(|| {})
}

/// The hub connection as renewals need it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HubSession {
    /// Whether this connection's `welcome` offered `rotate/1`: only then are
    /// the rotation messages sent on it.
    pub offered: bool,
    /// The hub's challenge nonce this connection answered: what a
    /// `rotation_ack` signs over.
    pub nonce: [u8; 32],
    /// Whether it signed in with the staged key (it then only reads the
    /// chain, to promote).
    pub staged_key: bool,
    /// When it signed in (this agent's clock).
    pub since_ms: u64,
}

#[derive(Default)]
struct Inner {
    session: Option<HubSession>,
    /// `rotation_stage`s waiting for the hub's answer, by nonce hash (hex).
    waiting: HashMap<String, oneshot::Sender<Value>>,
    /// The stagings the hub took this run, by nonce, with the `ready_ms` it
    /// said: what the same nonce is answered with again.
    taken: HashMap<[u8; 16], Option<u64>>,
    /// The connection signed in with the old key is to end, so the next
    /// signs in with the staged one (the chain names it now).
    switch: bool,
    /// The next connection is made at once, not after the back-off.
    again: bool,
    /// The renewal to the staged key is committed (the chain names it, or the
    /// hub closed with 4005): the key in use is retired, and never signs in
    /// again — a sign-in with it is the hub's evidence against this very
    /// device (`docs/host-identity-rotation.md` §3.8).
    committed: bool,
    /// When (wall clock, ms) the hub connection last heard from the hub.
    heard_ms: u64,
}

/// How recently (wall clock: a computer's sleep counts) the hub connection
/// must have heard from the hub for it to vouch that the key in use is
/// still current ([`Rotation::key_in_use_confirmed`]). The link pings every
/// 20 s, so a live hub is heard at least that often.
pub const LIVE_MS: u64 = 25_000;

/// Ends a hub connection's [`HubSession`] when dropped, however the
/// connection ends.
pub struct SessionGuard<'a>(pub &'a Rotation);

impl Drop for SessionGuard<'_> {
    fn drop(&mut self) {
        self.0.disconnected();
    }
}

/// What a running link keeps about renewals.
pub struct Rotation {
    inner: Mutex<Inner>,
    /// One `POST /rh/rotate` at a time.
    gate: tokio::sync::Mutex<()>,
    /// Wakes the hub connection when [`Inner::switch`] is set.
    pub(super) wake: tokio::sync::Notify,
}

impl Default for Rotation {
    fn default() -> Self {
        Self::new()
    }
}

impl Rotation {
    /// Nothing known yet.
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
            gate: tokio::sync::Mutex::new(()),
            wake: tokio::sync::Notify::new(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().expect("rotation")
    }

    /// A hub connection signed in.
    pub fn connected(&self, session: HubSession) {
        let mut inner = self.lock();
        inner.session = Some(session);
        inner.switch = false;
        inner.heard_ms = now_ms_u64();
    }

    /// The hub connection heard from the hub just now.
    pub fn heard(&self) {
        self.lock().heard_ms = now_ms_u64();
    }

    /// It went: whatever waited for it gets no answer.
    pub fn disconnected(&self) {
        let mut inner = self.lock();
        inner.session = None;
        inner.waiting.clear();
    }

    /// The hub connection, while it is up.
    pub fn session(&self) -> Option<HubSession> {
        self.lock().session
    }

    /// Whether the link is signed in to the hub with the key in use and has
    /// heard from the hub within [`LIVE_MS`] by the wall clock at `now` — the
    /// hub took the key and still talks on that connection, so no renewal has
    /// retired it: only then may this computer's device role sign in while a
    /// staged seed is kept ([`device_role_may_sign_in`]). A connection that
    /// merely looks open — a laptop waking from sleep, its socket dead and
    /// not yet noticed — vouches for nothing.
    pub fn key_in_use_confirmed(&self, now: u64) -> bool {
        let inner = self.lock();
        // A renewal committed (the chain names a staged key, or the hub closed
        // with 4005) retired the key in use, whatever that connection says.
        !inner.committed && inner.session.is_some_and(|s| !s.staged_key) && now.saturating_sub(inner.heard_ms) <= LIVE_MS
    }

    /// Whether the connection signed in with the old key should end now (and
    /// the next sign in with the staged key, at once); taken once.
    pub fn take_switch(&self) -> bool {
        let mut inner = self.lock();
        let switch = std::mem::take(&mut inner.switch);
        if switch {
            inner.again = true;
        }
        switch
    }

    /// The hub closed with 4005 (it committed a renewal of this device): with
    /// a staged seed, sign in with it next, at once.
    pub fn renewed_by_hub(&self) {
        let mut inner = self.lock();
        inner.again = true;
        inner.committed = true;
    }

    /// Whether the renewal to the staged key is committed: only the staged
    /// key signs in from now on, however often the hub turns it away.
    pub fn committed(&self) -> bool {
        self.lock().committed
    }

    /// Whether the next connection is made at once; taken once.
    pub fn take_again(&self) -> bool {
        std::mem::take(&mut self.lock().again)
    }

    /// The hub's `rotation_staged` / `rotation_refused`, to whoever waits for
    /// it; `false` when nobody does.
    pub fn answer(&self, value: &Value) -> bool {
        let Some(hash) = value["nonce_hash"].as_str() else { return false };
        let waiting = self.lock().waiting.remove(hash);
        match waiting {
            Some(tx) => tx.send(value.clone()).is_ok(),
            None => false,
        }
    }
}

/// `SHA-256(nonce)`, hex: how the hub names a request.
pub fn nonce_hash(nonce: &[u8; 16]) -> [u8; 32] {
    Sha256::digest(nonce).into()
}

/// The proof both keys sign (§3.2) for this device renewing from `old` to
/// `new` as `staged` says.
fn proof(account: &str, machine: &str, staged: &StagedSeed, old: &MachineIdentity, new: &MachineIdentity) -> Vec<u8> {
    chain::host_rotate_body(
        account,
        machine,
        staged.chain_seq,
        &staged.chain_head,
        &old.sign_public(),
        &old.dh_public(),
        &new.sign_public(),
        &new.dh_public(),
        &staged.nonce,
        staged.assurance,
    )
}

/// Whether this computer's device role (and its relay connections) may sign
/// in with the key in use now (`docs/host-identity-rotation.md` §3.5
/// 「不拿旧钥误伤自己」): always while no staged seed is kept; while one is,
/// only while the link is signed in with the key in use on a connection that
/// heard from the hub within [`LIVE_MS`] by the wall clock — a renewal
/// committed while this device slept, its chain still stale, would make
/// that key retired, and the hub keeps a retired key's sign-in as evidence
/// against this very device. Never once its own chain names other keys for
/// it ([`renewed_away`]: a renewal the link has not taken yet, or one made
/// elsewhere).
pub(super) fn device_role_may_sign_in(shared: &Shared) -> bool {
    device_role_may_sign_in_at(shared, now_ms_u64())
}

#[cfg(test)]
mod tests;
