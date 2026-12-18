/// The enrollment identity read back from `state.json` under
/// [`AgentFiles::state_lock`] before writing, so a stale writer cannot
/// overwrite a newer enrollment or roll back a longer chain.
#[derive(Debug, Deserialize)]
struct StateHeader {
    account: String,
    machine: String,
    enrolled_ms: u64,
    #[serde(default)]
    enroll_nonce: Option<String>,
    #[serde(default)]
    chain: Vec<String>,
}

/// Why [`AgentState::save_checked`] did not write `state.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SaveError {
    /// `state.json` on disk belongs to another enrollment, has more chain
    /// entries, or was removed since this state was loaded.
    Stale(String),
    /// The file or its lock could not be read or written.
    Io(String),
}

impl std::fmt::Display for SaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SaveError::Stale(m) | SaveError::Io(m) => f.write_str(m),
        }
    }
}

/// The file's shape.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StateFile {
    version: u32,
    hub: String,
    account: String,
    machine: String,
    fingerprint: String,
    genesis: Option<String>,
    chain: Vec<String>,
    first_seen: BTreeMap<u64, u64>,
    live_from: u64,
    replay: Vec<(String, String, u64)>,
    /// Whether `replay` is the whole guard (it is saved before every
    /// handshake reply leaves); an older file without it starts guarded.
    #[serde(default)]
    replay_complete: bool,
    attestations: Vec<String>,
    mk_epoch: Option<u32>,
    enrolled_ms: u64,
    /// What devices call this machine (encrypted in its status stream; the hub
    /// only ever knows the machine's id). `None`: the hostname.
    #[serde(default)]
    display_name: Option<String>,
    /// Chain alarms to tell every device about ([`Alarm`]).
    #[serde(default)]
    alarms: Vec<Alarm>,
    /// The newest changes to who is in the account this machine saw
    /// ([`AgentState::note_change`]), for the status stream.
    #[serde(default)]
    changes: Vec<Alarm>,
    /// When this machine learnt from its own chain (`RemoveMachine` naming
    /// it) that it was removed. Informational: [`AgentState::removed`] reads
    /// the chain itself.
    #[serde(default)]
    removed_ms: Option<u64>,
    /// Every device whose handshake this agent accepted, with when it first
    /// did (its own clock): [`AgentState::note_controller`].
    #[serde(default)]
    controllers: BTreeMap<String, u64>,
    /// The chain seq from which `controllers` is complete. `None` in a file
    /// from before the record was kept: it starts at the chain seq of the
    /// load that upgraded it.
    #[serde(default)]
    controllers_from: Option<u64>,
    /// When (this agent's clock) the record became complete.
    #[serde(default)]
    controllers_from_ms: Option<u64>,
    /// This machine's identity renewals as it saw them ([`RotationNote`]).
    #[serde(default)]
    rotation: RotationNote,
    /// Per-enrollment random identifier minted when an enrollment begins
    /// ([`AgentState::enrolling`]). Checked before overwriting `state.json`
    /// so stale state cannot clobber a newer enrollment. `None` only in state
    /// files written before this guard existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    enroll_nonce: Option<String>,
}

/// What this machine remembers of renewing its own identity key
/// (`docs/host-identity-rotation.md` §3.5): what the local settings show.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RotationNote {
    /// When it last took a renewed key (its own clock).
    #[serde(default)]
    pub renewed_ms: Option<u64>,
    /// The fingerprint of the key it renewed away from then.
    #[serde(default)]
    pub previous_fingerprint: Option<String>,
    /// When its own verified chain renewed this machine's identity to keys it
    /// does not hold (`foreign_rotation`): it holds only a retired key.
    #[serde(default)]
    pub foreign_ms: Option<u64>,
    /// Why (`renewed_elsewhere`).
    #[serde(default)]
    pub foreign_reason: Option<String>,
    /// When the hub last refused the key in use as `rotated` with no chain
    /// to show for it (not evidence: it waits to sync, and retries).
    #[serde(default)]
    pub refused_ms: Option<u64>,
    /// When the hub took this machine's dispute statement — its retired
    /// key's signature over the renewal that replaced it elsewhere
    /// ([`super::dispute`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_ms: Option<u64>,
    /// When its own verified chain renewed this machine to keys only a staged
    /// seed that does not read may hold: never taken for a
    /// replacement elsewhere; the link stops until the file is put right.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unreadable_ms: Option<u64>,
    /// A renewed key was promoted and the push keys have not been renewed
    /// with it yet: the next link start makes a new VAPID
    /// keypair and forgets every stored push subscription.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub push_renew: bool,
}

/// What [`AgentState::absorb`] did with a batch of chain entries.
#[derive(Debug)]
pub struct Absorbed {
    /// How many entries it took (the first batch's history included).
    pub applied: usize,
    /// The entries it took that are news — past what it had — to alert about.
    /// Never the first batch, which is the history that let this machine in.
    pub news: Vec<Entry>,
    /// Why it stopped short of the batch's end; what it took before stays.
    pub error: Option<droppen_proto::chain::ChainError>,
}

/// Which devices ever opened a channel to this machine, as this agent saw it,
/// published in the encrypted status stream as evidence: when a
/// device that could control this machine no longer can, the page asks for
/// the machine to be enrolled again and says whether that device ever
/// connected. Evidence, never a reason to stay quiet: a device that did
/// connect controlled this computer and could have edited this record.
///
/// Complete for every handshake this agent accepted while its chain was at
/// seq `from` or later: a fresh enrollment's record starts at 0 (nothing is
/// accepted before it), one from before the record was kept starts at the
/// seq it was loaded at. `seq` is this agent's chain when the record was
/// read: it refuses a device the chain no longer lets control it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Controllers {
    /// The chain seq from which `devices` is complete.
    pub from: u64,
    /// When (this agent's clock) it became complete.
    pub from_ms: u64,
    /// This agent's chain seq when the record was read.
    pub seq: u64,
    /// Every device it accepted a handshake from (since `from` at least), by id.
    pub devices: Vec<Controller>,
}

/// One device in [`Controllers`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Controller {
    /// Its device id.
    pub id: String,
    /// When this agent first accepted its handshake (its own clock).
    pub first_ms: u64,
}

/// What [`AgentState::note_controller`] changed, to take back.
#[derive(Debug)]
struct Noted {
    device: String,
    evicted: Vec<(String, u64)>,
    from: u64,
    from_ms: u64,
}

/// What [`AgentState::record_controller`] did with a device let in by a
/// handshake.
#[derive(Debug, PartialEq, Eq)]
pub enum Recorded {
    /// New to the record, and saved: the status should say so.
    New,
    /// On the record already, and saved.
    Known,
    /// New to the record, and the save failed: taken back — it is not let
    /// in, and its next handshake records (and saves) it again.
    Unsaved(String),
    /// On the (saved) record already; this save failed: let in all the same.
    KnownUnsaved(String),
    /// `state.json` on disk belongs to a newer enrollment or was removed:
    /// taken back (if new), never let in, and the caller should stop this
    /// stale link.
    Stale(String),
}

/// Something every device must hear about: this agent was served a device
/// chain that conflicts with its own (a fork, a rollback, another genesis).
/// Kept in `state.json`, published in the encrypted status stream and on
/// `/rh/info`, and pushed: a fork must reach every device, not only the log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Alarm {
    /// When this agent raised it (its own clock).
    pub at_ms: u64,
    /// What it saw, in words.
    pub what: String,
}
