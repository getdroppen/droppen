//! The retired key's dispute statement (`docs/host-identity-rotation.md`
//! §3.8 「证据：退役钥签的争议声明」).
//!
//! When this device's own verified chain renewed it to keys it does not hold
//! ([`super::rotation::Verdict::Foreign`]), whoever else held its key won. A
//! sign-in with the retired key is no evidence of it (two wall clocks cannot
//! order it against the renewal, and the hub only records such a sign-in).
//! The evidence is a statement the retired key signs over the hash of the
//! disputed `RotateHostKey` — signable only once that entry was seen
//! ([`droppen_proto::chain::sign_rotate_dispute`]):
//!
//! - **Made** from the chain: the entry that retired the key this device
//!   holds, its hash and the sign key it installed, signed with that key
//!   ([`statement`]).
//! - **Kept** before anything is sent: `agent/rotation-dispute-<seq>-<id>.json`,
//!   written whole and flushed ([`AgentFiles::keep_dispute`]). It needs no seed and holds no
//!   secret, so it outlives "add this device again with a new identity" and
//!   "disconnect" alike, until the hub has it.
//! - **Delivered** to `POST /v1/rotations/{host}/disputes` `{seq, entry_hash,
//!   sig}` — no session: the signature is the credential — until the hub
//!   says 200, or 410 `host_removed` (then it stops). Anything else is tried
//!   again 30 s later, doubling to 10 minutes, and again at every start
//!   ([`AgentFiles::deliver_disputes`]), enrolled or not. The hub's 200 is noted as
//!   `RotationNote.evidence_ms` (while that enrollment is still here); then,
//!   as after a 410, the file is marked done and deleted.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use droppen_proto::chain;
use droppen_proto::identity::MachineIdentity;
use droppen_proto::wire::agent::DisputePost;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::state::AgentState;
use super::AgentFiles;
use crate::aggregator::hub::HubOriginExt;
use droppen_base::text::hex;
use droppen_base::time::now_ms_u64;

/// The first wait after a delivery that failed…
#[cfg(not(test))]
const RETRY_FIRST: Duration = Duration::from_secs(30);
#[cfg(test)]
const RETRY_FIRST: Duration = Duration::from_millis(100);
/// …doubling up to this.
#[cfg(not(test))]
const RETRY_MAX: Duration = Duration::from_secs(10 * 60);
#[cfg(test)]
const RETRY_MAX: Duration = Duration::from_millis(400);
/// How long one delivery may take.
#[cfg(not(test))]
const POST_WAIT: Duration = Duration::from_secs(20);
#[cfg(test)]
const POST_WAIT: Duration = Duration::from_millis(700);

/// One statement as kept on disk (camelCase).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Statement {
    /// 1.
    pub version: u32,
    /// The hub it goes to (`wss://…`, the enrollment's).
    pub hub: String,
    /// The account…
    pub account: String,
    /// …and this device's id there (the host whose renewal it disputes).
    pub host: String,
    /// The disputed `RotateHostKey` entry.
    pub seq: u64,
    /// Its chain hash (hex, 32 bytes).
    pub entry_hash: String,
    /// The sign key it installed (hex, 32 bytes).
    pub new_sign: String,
    /// The retired key's signature (hex, 64 bytes).
    pub sig: String,
    /// When it was made (this device's clock).
    pub created_ms: u64,
    /// When the hub took it (200).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acked_ms: Option<u64>,
    /// Why delivering it stopped without a 200 (`host_removed`: 410).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped: Option<String>,
}

impl Statement {
    /// Whether it still waits to be delivered.
    pub fn pending(&self) -> bool {
        self.acked_ms.is_none() && self.stopped.is_none()
    }

    /// Where it is kept ([`AgentFiles::dispute`]).
    pub fn path(&self, files: &AgentFiles) -> PathBuf {
        files.dispute(&self.account, &self.host, self.seq, &self.entry_hash)
    }

    /// Whether `other` is this very statement: the same renewal of the same
    /// host in the same account, signed alike (when it was made, and whether
    /// it was delivered, aside).
    fn same(&self, other: &Statement) -> bool {
        (&self.account, &self.host, self.seq, &self.entry_hash, &self.new_sign, &self.sig)
            == (&other.account, &other.host, other.seq, &other.entry_hash, &other.new_sign, &other.sig)
    }
}

impl AgentFiles {
    /// `<instance dir>/agent/rotation-dispute-<seq>-<id>.json`, `<id>` naming the
    /// account, the host and the disputed entry's hash: a seq is
    /// only a place on one account's chain, and this instance may have disputed
    /// renewals in more than one enrollment (added again, signed up elsewhere).
    pub(crate) fn dispute(&self, account: &str, host: &str, seq: u64, entry_hash: &str) -> PathBuf {
        use sha2::{Digest, Sha256};
        let mut id = Sha256::new();
        for part in [account.as_bytes(), host.as_bytes(), &seq.to_be_bytes(), entry_hash.as_bytes()] {
            id.update((part.len() as u32).to_be_bytes());
            id.update(part);
        }
        let id = id.finalize();
        self.machine_key().with_file_name(format!("rotation-dispute-{seq}-{}.json", hex(&id[..12])))
    }
}

/// The statement this device makes against the renewal that retired
/// `current` (the key it holds) on `st`'s verified chain — the
/// `RotateHostKey` at the end of the span `current` was this device's key
/// (`keys_at(host, seq − 1)`), however many renewals came after it. `None`
/// when the chain retired no key of this device that it holds.
pub fn statement(st: &AgentState, current: &MachineIdentity, now: u64) -> Option<Statement> {
    let chain = st.chain.as_ref()?;
    let record = chain.device_record(&st.machine)?;
    let seq = record.retired.iter().find(|r| r.sign_key == current.sign_public())?.until_seq;
    if chain.keys_at(&st.machine, seq.checked_sub(1)?)?.sign_key != current.sign_public() {
        return None;
    }
    let entry_hash = chain.hash_at(seq)?;
    let new_sign = chain.keys_at(&st.machine, seq)?.sign_key;
    let sig = chain::sign_rotate_dispute(current.signing_key(), &st.account, &st.machine, seq, &entry_hash, &new_sign);
    // Checked as every device will check it, before it is kept.
    if !chain.verify_rotate_dispute(&st.machine, seq, &sig) {
        tracing::error!(seq, "the dispute statement this device made does not verify on its own chain: not kept");
        return None;
    }
    Some(Statement {
        version: 1,
        hub: st.hub.clone(),
        account: st.account.clone(),
        host: st.machine.clone(),
        seq,
        entry_hash: hex(&entry_hash),
        new_sign: hex(&new_sign),
        sig: hex(&sig),
        created_ms: now,
        acked_ms: None,
        stopped: None,
    })
}

impl AgentFiles {
    /// Keep `s` (0600, written whole, the directory flushed) unless this very
    /// statement is kept already: `true` when it was written now. What is in its
    /// place is read and compared, never taken for it by its name alone; one that
    /// does not read, or is another statement, gives way.
    pub(crate) fn keep_dispute(&self, s: &Statement) -> Result<bool, String> {
        let path = s.path(self);
        match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<Statement>(&bytes) {
                Ok(kept) if kept.same(s) => return Ok(false),
                _ => tracing::warn!(path = %path.display(), "another (or unreadable) dispute statement where this one goes: replaced"),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{}: {e}", path.display())),
        }
        write(&path, s)?;
        Ok(true)
    }
}

fn write(path: &std::path::Path, s: &Statement) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(s).map_err(|e| e.to_string())?;
    droppen_base::fsutil::write_private_reporting_path(path, &bytes)?;
    super::sync_dir(path);
    Ok(())
}

impl AgentFiles {
    /// Every statement this instance keeps, by entry.
    pub(crate) fn kept_disputes(&self) -> Vec<(PathBuf, Statement)> {
        let key = self.machine_key();
        let Some(Ok(entries)) = key.parent().map(std::fs::read_dir) else {
            return Vec::new();
        };
        let mut out: Vec<(PathBuf, Statement)> = entries
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_str().is_some_and(|n| n.starts_with("rotation-dispute-") && n.ends_with(".json")))
            .filter_map(|e| {
                let read = std::fs::read(e.path()).ok().and_then(|b| serde_json::from_slice::<Statement>(&b).ok());
                if read.is_none() {
                    tracing::warn!(path = %e.path().display(), "a dispute statement that does not read: not delivered");
                }
                read.map(|s| (e.path(), s))
            })
            .collect();
        out.sort_by_key(|(_, s)| s.seq);
        out
    }
}

/// What the hub did with one delivery.
#[derive(Debug, PartialEq, Eq)]
enum Delivery {
    /// 200: it holds the evidence.
    Acked,
    /// 410 `host_removed`: nobody needs it any more.
    Removed,
    /// Anything else (its trouble, a timeout, the network): again later.
    Again(String),
}

/// A host id as one path segment (ids are `[A-Za-z0-9_-]`; anything else escaped).
fn segment(id: &str) -> String {
    id.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

async fn post(http: &reqwest::Client, s: &Statement) -> Delivery {
    let url = format!(
        "{}/v1/rotations/{}/disputes",
        s.hub.http_base().trim_end_matches('/'),
        segment(&s.host)
    );
    let body = DisputePost {
        seq: s.seq,
        entry_hash: s.entry_hash.clone(),
        sig: s.sig.clone(),
    };
    let sent = tokio::time::timeout(POST_WAIT, async {
        let response = http.post(&url).json(&body).send().await.map_err(|e| e.without_url().to_string())?;
        let status = response.status().as_u16();
        let answer: Value = response.json().await.unwrap_or(Value::Null);
        Ok::<_, String>((status, answer))
    })
    .await;
    match sent {
        Ok(Ok((200, _))) => Delivery::Acked,
        Ok(Ok((410, _))) => Delivery::Removed,
        Ok(Ok((status, answer))) => Delivery::Again(format!("{status} {}", answer["error"].as_str().unwrap_or_default())),
        Ok(Err(error)) => Delivery::Again(error),
        Err(_) => Delivery::Again("the hub did not answer in time".into()),
    }
}

/// The deliveries running, by agent directory: a generation and the task.
static RUNNING: LazyLock<Mutex<HashMap<PathBuf, (u64, tokio::task::AbortHandle)>>> = LazyLock::new(Default::default);
static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Removes its delivery from [`RUNNING`] however it ends (aborted included).
struct Running(PathBuf, u64);

impl Drop for Running {
    fn drop(&mut self) {
        let mut running = RUNNING.lock().expect("dispute deliveries");
        if running.get(&self.0).is_some_and(|(g, _)| *g == self.1) {
            running.remove(&self.0);
        }
    }
}

impl AgentFiles {
    fn state_dir(&self) -> PathBuf {
        self.machine_key().parent().map(std::path::Path::to_path_buf).unwrap_or_default()
    }
}

impl AgentFiles {
    /// Deliver every statement this instance keeps that the hub has not taken —
    /// at start, and whenever one is made. One delivery task per instance; none
    /// when nothing waits (or outside a runtime).
    pub fn deliver_disputes(&self) {
        if !self.kept_disputes().iter().any(|(_, s)| s.pending()) {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            tracing::warn!("no runtime to deliver this device's dispute statement now: at the next start");
            return;
        };
        let dir = self.state_dir();
        let mut running = RUNNING.lock().expect("dispute deliveries");
        if running.contains_key(&dir) {
            return;
        }
        let generation = GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let guard = Running(dir.clone(), generation);
        let task = runtime.spawn(self.clone().deliver_disputes_loop(guard));
        running.insert(dir, (generation, task.abort_handle()));
    }
}

impl AgentFiles {
    /// Tests: the delivery task ends as the process would.
    #[cfg(test)]
    pub(crate) fn stop_dispute_delivery(&self) {
        if let Some((_, task)) = RUNNING.lock().expect("dispute deliveries").get(&self.state_dir()) {
            task.abort();
        }
    }
}

impl AgentFiles {
    /// Tests: whether a delivery task runs for this instance.
    #[cfg(test)]
    pub(crate) fn delivering_disputes(&self) -> bool {
        RUNNING.lock().expect("dispute deliveries").contains_key(&self.state_dir())
    }
}

impl AgentFiles {
    async fn deliver_disputes_loop(self, guard: Running) {
        crate::aggregator::traffic::install_client_tap();
        droppen_base::outbound::ensure_tls_provider();
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_default();
        let mut wait = RETRY_FIRST;
        loop {
            let pending: Vec<(PathBuf, Statement)> = {
                // Checked and given up under the lock, so a statement kept right
                // after is never left without a delivery ([`AgentFiles::deliver_disputes`]).
                let mut running = RUNNING.lock().expect("dispute deliveries");
                let pending: Vec<_> = self.kept_disputes().into_iter().filter(|(_, s)| s.pending()).collect();
                if pending.is_empty() {
                    if running.get(&guard.0).is_some_and(|(g, _)| *g == guard.1) {
                        running.remove(&guard.0);
                    }
                    return;
                }
                pending
            };
            let mut again = false;
            for (path, mut s) in pending {
                match post(&http, &s).await {
                    Delivery::Acked => {
                        let at = now_ms_u64();
                        tracing::warn!(seq = s.seq, "the hub took this device's dispute statement against the renewal that replaced its key");
                        s.acked_ms = Some(at);
                        self.note_dispute_evidence(&s, at);
                        done(&path, &s);
                    }
                    Delivery::Removed => {
                        tracing::info!(seq = s.seq, "the hub says this device was removed: its dispute statement is not delivered any more");
                        s.stopped = Some("host_removed".into());
                        done(&path, &s);
                    }
                    Delivery::Again(why) => {
                        tracing::warn!(seq = s.seq, %why, "cannot deliver this device's dispute statement yet; trying again in {wait:?}");
                        again = true;
                    }
                }
            }
            if again {
                tokio::time::sleep(wait).await;
                wait = (wait * 2).min(RETRY_MAX);
            }
        }
    }
}

/// Delivering `s` is over (200, or 410): it is marked so first — a crash
/// right after never sends it again — and then deleted; nothing needs it
/// any more.
fn done(path: &std::path::Path, s: &Statement) {
    if let Err(error) = write(path, s) {
        tracing::error!(%error, "cannot note that delivering the dispute statement is over");
        return;
    }
    match std::fs::remove_file(path) {
        Ok(()) => super::sync_dir(path),
        Err(error) => tracing::warn!(%error, "cannot delete a dispute statement delivered already (it is not sent again)"),
    }
}

/// Whether `path` (a file in `agent/`) is a dispute statement still to be
/// delivered: what "disconnect" keeps ([`AgentFiles::unenroll`]) —
/// signed evidence with no secret in it, which the hub may not have yet.
pub fn is_pending_statement(path: &std::path::Path) -> bool {
    let named = path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with("rotation-dispute-") && n.ends_with(".json"));
    named
        && std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Statement>(&b).ok())
            .is_some_and(|s| s.pending())
}

impl AgentFiles {
    /// The hub took `s`: noted for the local settings — in the state of the
    /// enrollment it disputes, when that is still the one here (it stopped on
    /// the verdict: nothing else writes it meanwhile).
    fn note_dispute_evidence(&self, s: &Statement, at: u64) {
        let Ok(Some(mut st)) = AgentState::load(self) else { return };
        if st.account != s.account || st.machine != s.host || st.rotation.foreign_ms.is_none() {
            return;
        }
        st.rotation.evidence_ms.get_or_insert(at);
        if let Err(error) = st.save(self) {
            tracing::error!(%error, "cannot note the delivered dispute statement");
        }
    }
}

#[cfg(test)]
mod tests;
