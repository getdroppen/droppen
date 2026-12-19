//! The agent's encrypted streams (`docs/cross-machine-architecture.md` §5
//! "加密流"): a copy of this machine's session list, status and session
//! transcripts on the hub, sealed under keys derived from `MK`, so the
//! account's devices can read them while the machine is off.
//!
//! - **index** — the session list's rows ([`content::index_rows`]): the
//!   machine's own sessions of the last 30 days ([`content::Scope`]).
//! - **status** — what the UI shows about the machine (name, versions,
//!   quota readings, account names; no credential), every minute if changed.
//! - **one stream per session** in scope — the feed's normalised items in its
//!   replace-from deltas.
//!
//! The task polls (every [`LIST_EVERY`]) rather than following each feed: what
//! it writes is a copy for offline reading, a few seconds behind is fine, and
//! a delta covering several changes is one record rather than one per change
//! — no keystroke ever becomes an append. Drafts go out only as `EPHEMERAL`
//! frames, never stored, and only for streams the hub says somebody is
//! reading.
//!
//! First enrolment backfills every session in scope, newest first, through a
//! byte budget ([`BACKFILL_BYTES_PER_SEC`]) and at most [`MAX_IN_FLIGHT`]
//! requests at a time; a session with more than [`PAGES_OVER`] of history goes
//! up as snapshot pages and a manifest rather than as records. A stream whose
//! tail grows past its state is compacted the same way ([`writer::Plan`]), and
//! so is one whose tail has been idle for [`COMPACT_IDLE`], whose oldest
//! uncovered record is [`COMPACT_OLDEST`] old (the hub keeps tails in Redis,
//! short), or that the hub refused an append for with `compact` — or with
//! `quota`, while that append, still written ahead, waits to go again
//! ([`QUOTA_WAIT`]) for the room the checkpoint lets the hub make; one
//! the hub disagrees with (a `CONFLICT`), whose transcript is rewritten under
//! it, or that is in an older `MK` epoch, is rebuilt from the transcript with a
//! rebase. [`writer`] has the write-ahead and `ACK` rules, [`store`] the
//! persistence.
//!
//! The account's plan bounds the copy ([`retention`]): sessions outside the
//! retention window are deleted from it, a long live session's oldest pages
//! are trimmed at its checkpoints, the index and status get a write at least
//! daily, and above 90% of the storage quota the least recently updated
//! sessions' copies go to make room.
//!
//! Once a device reads them, streams are named per key epoch ([`naming`]): a
//! rotation moves them to new names, and re-encryption is that move.

#[cfg(test)]
mod compaction_tests;
pub(crate) mod content;
mod events;
pub(crate) mod naming;
mod plan;
#[cfg(test)]
mod quota_tests;
pub(crate) mod retention;
mod rounds;
mod sessions;
pub mod source;
pub(crate) mod store;
#[cfg(any(test, feature = "test-support"))]
pub mod test_transcripts;
pub(crate) mod writer;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use droppen_proto::frame::Frame;
use droppen_proto::record::StreamId;
use ed25519_dalek::SigningKey;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::AgentFiles;
#[cfg(test)]
use content::SessionCursor;
use content::{CliVersions, Scope};
use plan::short;
#[cfg(test)]
use plan::{copy_start, ms_iso, session_plan, SessionPlanMode, SessionPlanRequest};
use retention::HubPlan;
use rounds::manifests_to_resign;
#[cfg(test)]
use rounds::save_resign;
use source::StreamSource;
#[cfg(test)]
use store::{Checkpoint, Kind, NewStream, PageRef};
use store::{Row, Store};
use writer::Writer;
#[cfg(test)]
use writer::{PageSpec, Plan};

use super::bridge::Loopback;

/// How often the session list and transcripts are compared with the copy.
pub const LIST_EVERY: Duration = Duration::from_secs(3);
/// How often the machine status is gathered.
pub const STATUS_EVERY: Duration = Duration::from_secs(60);
/// Heartbeat heads, every stream alike: index and status streams beating
/// every minute and sessions every half hour would tell the hub which stream
/// is which. The index's beat is what "as of" means offline, so that is good
/// to five minutes.
pub const HEARTBEAT_EVERY: Duration = Duration::from_secs(5 * 60);
/// Requests in flight at once, over all streams.
pub const MAX_IN_FLIGHT: usize = 4;
/// What the copy may send a second (records and pages), the first backfill included.
pub const BACKFILL_BYTES_PER_SEC: u64 = 1024 * 1024;
/// A session with more history than this is backfilled as pages.
pub const PAGES_OVER: usize = 64 * 1024;
/// A delta bigger than this is sent as a rebuild (pages) instead.
pub const REBUILD_OVER: usize = 4 * 1024 * 1024;
/// Compaction: when the tail has this many records (`DROPPEN_AGENT_COMPACT_RECORDS`)…
pub const COMPACT_RECORDS: u64 = 128;
/// …or more bytes than this and than the state it describes.
pub const COMPACT_MIN_BYTES: i64 = 512 * 1024;
/// The least time between two checkpoints of one stream (`DROPPEN_AGENT_COMPACT_EVERY_SECS`).
pub const COMPACT_EVERY: Duration = Duration::from_secs(60);
/// …and a tail with no append for this long is compacted (`DROPPEN_AGENT_COMPACT_IDLE_SECS`)…
pub const COMPACT_IDLE: Duration = Duration::from_secs(5 * 60);
/// …as is one whose oldest uncovered record is this old (`DROPPEN_AGENT_COMPACT_OLDEST_SECS`).
pub const COMPACT_OLDEST: Duration = Duration::from_secs(30 * 60);
/// An append the hub refused with `quota` waits this long before it goes
/// again, written ahead as it was — counted from the refusal, and again from
/// the checkpoint taken meanwhile ([`Sync::quota_refused`]): what makes the
/// room it waits for is the hub trimming what that checkpoint covers, which
/// it does a grace after (ten minutes on a hub with default settings) at
/// its next sweep (every thirty seconds). Ten minutes on the dot would come
/// back just before that trim, be refused again, and wait twice as long.
pub const QUOTA_WAIT: Duration = Duration::from_secs(11 * 60);
/// …twice as long each time it is refused again, up to this. Each wait is
/// up to a tenth longer at random — the longest from a little under this —
/// so streams refused together do not all go again together.
pub const QUOTA_WAIT_MAX: Duration = Duration::from_secs(30 * 60);
/// Initial in-memory back-off when local compaction of a stream fails.
pub const COMPACT_RETRY_INITIAL: Duration = Duration::from_secs(60);
/// Upper bound on in-memory exponential back-off for a stream whose compaction
/// keeps failing (e.g. its local transcript file is gone).
pub const COMPACT_RETRY_MAX: Duration = Duration::from_secs(6 * 60 * 60);
/// At most one throttled warning per failing stream this often once at the cap.
const COMPACT_WARN_EVERY: Duration = Duration::from_secs(24 * 60 * 60);
/// Bound how many local compaction failures one 500 ms tick absorbs so a burst
/// of missing files cannot stall the sync event loop.
const MAX_COMPACT_FAILURES_PER_ROUND: usize = 32;

/// When to compact, overridable for tests and the acceptance run.
#[derive(Debug, Clone, Copy)]
struct Compaction {
    records: u64,
    every: Duration,
    idle: Duration,
    oldest: Duration,
}

fn compaction() -> Compaction {
    static AT: std::sync::OnceLock<Compaction> = std::sync::OnceLock::new();
    *AT.get_or_init(|| {
        let env = |name: &str| droppen_base::env::var(name).and_then(|v| v.parse::<u64>().ok());
        Compaction {
            records: env("DROPPEN_AGENT_COMPACT_RECORDS").unwrap_or(COMPACT_RECORDS).max(1),
            every: env("DROPPEN_AGENT_COMPACT_EVERY_SECS").map_or(COMPACT_EVERY, Duration::from_secs),
            idle: env("DROPPEN_AGENT_COMPACT_IDLE_SECS").map_or(COMPACT_IDLE, Duration::from_secs),
            oldest: env("DROPPEN_AGENT_COMPACT_OLDEST_SECS").map_or(COMPACT_OLDEST, Duration::from_secs),
        }
    })
}

impl Compaction {
    /// Whether `row`'s tail is due a checkpoint at `now` (ms); `asked`: the
    /// hub refused an append with `compact` (or with `quota`: [`Sync::quota_refused`]).
    fn due(&self, row: &Row, now: u64, asked: bool) -> bool {
        if asked {
            return true;
        }
        if row.tail_records == 0 {
            return false;
        }
        let ms = |d: Duration| d.as_millis() as u64;
        let big = row.tail_records >= self.records || row.tail_bytes > COMPACT_MIN_BYTES.max(row.state_bytes);
        let idle = now.saturating_sub(row.updated_ms) >= ms(self.idle);
        let old = row.tail_since_ms.is_some_and(|t| now.saturating_sub(t) >= ms(self.oldest));
        (big || idle || old) && row.checkpoint_ms.is_none_or(|t| now.saturating_sub(t) >= ms(self.every))
    }
}

/// How long an append refused with `quota` for the `refusals`th time in a
/// row waits: [`QUOTA_WAIT`], doubling up to a tenth under
/// [`QUOTA_WAIT_MAX`], and `spread` (in `[0, 1]`) of a tenth more.
fn quota_wait(refusals: u32, spread: f64) -> Duration {
    let base = QUOTA_WAIT
        .saturating_mul(1 << refusals.saturating_sub(1).min(8))
        .min(QUOTA_WAIT_MAX.mul_f64(10.0 / 11.0));
    base + base.mul_f64(spread.clamp(0.0, 1.0) / 10.0)
}

/// A stream whose written-ahead append the hub refused with `quota`.
#[derive(Debug, Clone, Copy)]
struct Held {
    /// The append goes again then (not before, not even after a reconnect).
    until: Instant,
    /// Refused this many times in a row.
    refusals: u32,
}

/// Exponential back-off for the `failures`th local compaction failure in a row:
/// [`COMPACT_RETRY_INITIAL`], doubling up to [`COMPACT_RETRY_MAX`].
fn compact_retry_wait(failures: u32) -> Duration {
    let shift = failures.saturating_sub(1).min(16);
    COMPACT_RETRY_INITIAL.saturating_mul(1u32 << shift).min(COMPACT_RETRY_MAX)
}

/// A stream whose local compaction failed or was deferred for storage, waiting
/// in memory before trying again. Kept in memory only: restarting the agent
/// clears back-off state and restarts from [`COMPACT_RETRY_INITIAL`].
#[derive(Debug, Clone, Copy)]
struct CompactRetry {
    until: Instant,
    failures: u32,
    warned_capped: bool,
    warned_at: Instant,
    /// True when skipped solely because `storage_full()` blocked a routine
    /// archived rebase; cleared immediately once storage has room or on an
    /// explicit `asked` compaction.
    deferred_for_storage: bool,
}

/// Why local compaction of one session stream failed before sending frames.
#[derive(Debug)]
enum CompactFailure {
    /// No local transcript file was found (active or archived), or the source
    /// is unknown to this build.
    Missing(String),
    /// A transient or local-state failure (unreadable file, transcript moved on,
    /// or sealing error).
    Transient(String),
    /// Routine archived full-transcript rebase deferred while account storage
    /// quota is full (`storage_full()`).
    StorageFull,
}

impl CompactFailure {
    fn is_missing(&self) -> bool {
        matches!(self, Self::Missing(_))
    }

    fn reason(&self) -> &str {
        match self {
            Self::Missing(msg) | Self::Transient(msg) => msg,
            Self::StorageFull => "account storage is full",
        }
    }
}

/// A marked session the list does not name is tried again after this.
const GONE_RETRY: Duration = Duration::from_secs(60);
/// A stream whose re-encryption failed otherwise (a transcript that cannot be
/// read) is tried again after this, not at the next round a few seconds on.
const REENCRYPT_RETRY: Duration = Duration::from_secs(30);
/// Drafts to live readers: at most one frame per stream this often.
pub const DRAFT_EVERY: Duration = Duration::from_millis(300);
/// Where `streams.db` keeps the account's plan.
const PLAN_KEY: &str = "plan";

/// What the link tells the sync task.
pub enum Event {
    /// Signed in; frames go out through this until [`Event::Disconnected`].
    /// The link is up: where frames and control messages to the hub go.
    Connected(mpsc::UnboundedSender<Frame>, mpsc::UnboundedSender<String>),
    /// The connection went; nothing in flight will be answered.
    Disconnected,
    /// `ACK` or `CONFLICT`.
    Frame(Frame),
    /// `stream_refused` / `stream_watched`.
    Control(Value),
    /// A machine key arrived (in a channel or from the mailbox). With
    /// `reencrypt`, every stream is rebuilt under it and the old ciphertext
    /// goes; otherwise new records simply use it.
    KeysChanged {
        /// Rebuild every stream under the new key and drop the old ciphertext.
        reencrypt: bool,
    },
    /// The name devices show for this machine changed.
    DisplayName(Option<String>),
    /// The machine's chain alarms changed ([`super::state::Alarm`]): every
    /// device reads them in the status stream.
    Alarms(Vec<super::state::Alarm>),
    /// The account changes this machine saw ([`super::state::AgentState::note_change`]):
    /// every device reads them in the status stream.
    Changes(Vec<super::state::Alarm>),
    /// A device's channel hello said it reads streams named per key epoch
    /// (`streams/2`, [`naming`]).
    ReadsEpochNames,
    /// A device opened a channel for the first time, or the chain moved on:
    /// the status's `controllers` ([`Options::controllers`]) changed.
    Controllers,
}

/// The link's handle on the sync task.
#[derive(Clone)]
pub struct Handle {
    tx: mpsc::UnboundedSender<Event>,
}

impl Handle {
    /// A handle with no sync task behind it (tests of the link).
    #[cfg(test)]
    pub fn detached() -> Handle {
        let (tx, _rx) = mpsc::unbounded_channel();
        Handle { tx }
    }

    /// A handle whose events a test reads instead of a sync task.
    #[cfg(test)]
    pub fn captured() -> (Handle, mpsc::UnboundedReceiver<Event>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (Handle { tx }, rx)
    }

    /// Tell the sync task about the link.
    pub fn send(&self, event: Event) {
        let _ = self.tx.send(event);
    }
}

/// Whether machine key `epoch` is the one the chain committed for it.
pub type KeyCheck = Arc<dyn Fn(u32, &[u8; 32]) -> bool + Send + std::marker::Sync>;

/// Which devices ever opened a channel to this machine, with its chain as it
/// is now ([`super::state::AgentState::controllers`]), read when a status
/// body is built.
pub type ControllersView = Arc<dyn Fn() -> Option<super::state::Controllers> + Send + std::marker::Sync>;

/// What the sync task starts with.
pub struct Options {
    /// What devices call this machine (`None`: its hostname).
    pub display_name: Option<String>,
    /// The machine's chain alarms, for the status stream.
    pub alarms: Vec<super::state::Alarm>,
    /// The account changes it saw, for the status stream.
    pub changes: Vec<super::state::Alarm>,
    /// Which stored machine keys the writer may use: only those the chain
    /// committed ([`committed_only`]).
    pub committed: KeyCheck,
    /// The status's `controllers`, read from the agent state each time.
    pub controllers: ControllersView,
}

/// The machine keys of `keys` that `check` says the chain committed; the
/// rest are skipped, with a warning.
pub fn committed_only(keys: BTreeMap<u32, zeroize::Zeroizing<[u8; 32]>>, check: &KeyCheck) -> BTreeMap<u32, zeroize::Zeroizing<[u8; 32]>> {
    keys.into_iter()
        .filter(|(epoch, key)| {
            let ok = check(*epoch, key);
            if !ok {
                tracing::warn!(epoch, "a stored machine key the chain does not commit (yet): not sealing under it");
            }
            ok
        })
        .collect()
}

/// Start the sync task for this enrolled instance; it ends with `cancel`
/// (the join handle says when its store is closed).
pub fn spawn(
    files: &AgentFiles,
    source: Arc<dyn StreamSource>,
    signing: SigningKey,
    loopback: Arc<Loopback>,
    options: Options,
    cancel: CancellationToken,
) -> (Handle, tokio::task::JoinHandle<()>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let mut sync = Sync::new(files, source, signing, loopback, options);
    let task = tokio::spawn(async move { sync.run(rx, cancel).await });
    (Handle { tx }, task)
}

/// A byte budget a second, refilled continuously, bursting to four seconds' worth.
struct Budget {
    rate: f64,
    tokens: f64,
    at: Instant,
}

impl Budget {
    fn new(rate: u64) -> Self {
        Self {
            rate: rate as f64,
            tokens: rate as f64 * 4.0,
            at: Instant::now(),
        }
    }

    fn available(&mut self) -> bool {
        let now = Instant::now();
        self.tokens = (self.tokens + now.duration_since(self.at).as_secs_f64() * self.rate).min(self.rate * 4.0);
        self.at = now;
        self.tokens > 0.0
    }

    fn spend(&mut self, bytes: usize) {
        self.tokens -= bytes as f64;
    }
}

struct Sync {
    files: AgentFiles,
    /// The sessions it copies.
    source: Arc<dyn StreamSource>,
    loopback: Arc<Loopback>,
    writer: Writer,
    out: Option<mpsc::UnboundedSender<Frame>>,
    scope: Scope,
    /// Streams to leave alone until then (a refusal's back-off).
    retry_at: HashMap<StreamId, Instant>,
    watched: HashSet<StreamId>,
    drafts: HashMap<StreamId, tokio::task::JoinHandle<()>>,
    /// The transcript signature each session stream was last compared at.
    seen_sig: HashMap<StreamId, String>,
    last_list: Option<Instant>,
    last_status: Option<Instant>,
    beats: HashMap<StreamId, Instant>,
    budget: Budget,
    cli: Option<(Instant, Option<CliVersions>)>,
    /// Session streams' names, for drafts: stream → (source, id).
    names: HashMap<StreamId, (String, String)>,
    /// What devices call this machine (`None`: its hostname).
    display_name: Option<String>,
    /// Chain alarms every device should see (status stream `alarms`).
    alarms: Vec<super::state::Alarm>,
    /// Account changes every device should see (status stream `changes`).
    changes: Vec<super::state::Alarm>,
    /// Which stored machine keys the chain committed.
    committed: KeyCheck,
    /// Which devices ever opened a channel (status stream `controllers`).
    controllers: ControllersView,
    /// Streams to rebuild under the newest key, deleting what was before, and
    /// the epoch each must reach: kept in `streams.db` until the hub
    /// acknowledges the rebuilt copy. Named per epoch ([`naming`]): streams
    /// to move to a name of that epoch, kept until the old one is deleted.
    reencrypt: HashMap<StreamId, u32>,
    /// Control messages to the hub.
    text: Option<mpsc::UnboundedSender<String>>,
    /// Streams the hub refused an append for with `compact`: checkpoint first.
    /// Also those it refused one for with `quota` that hold records no
    /// manifest covers: checkpointed while the append waits ([`Sync::quota_refused`]).
    compact_now: HashSet<StreamId>,
    /// Streams whose written-ahead append the hub refused with `quota` (the
    /// account's storage, or the room its tails may take on the hub): the
    /// append waits, while the records the hub has are checkpointed, so it
    /// can trim them and make the room.
    held: HashMap<StreamId, Held>,
    /// Streams whose local compaction failed or was deferred for storage:
    /// exponential in-memory back-off so failing or missing-file streams never
    /// starve healthy ones and never hammer `streams.db` with `touch_checkpoint`
    /// writes. Kept in memory only (resets on restart).
    compact_retry: HashMap<StreamId, CompactRetry>,
    /// `DROPPEN_AGENT_SYNC_DAYS`: the window when the plan keeps longer, or says nothing.
    env_days: u64,
    /// The account's plan as the hub last told it (kept in `streams.db`).
    plan: Option<HubPlan>,
    /// The plan came on this connection: its usage figure is recent enough to
    /// delete copies for (one kept from before a restart is not).
    plan_fresh: bool,
    /// What this agent deleted for space since the hub last said the usage.
    freed: u64,
    /// When the retention last changed: copies checkpointed before it are
    /// trimmed at once rather than within the hour.
    retention_since: u64,
    /// A device reads streams named per key epoch: name them so ([`naming`]).
    /// Until then (`false`), every name is the first epoch's, as before.
    streams2: bool,
    /// A rotation's session migration starts at a random moment within this.
    migrate_within: Duration,
    /// Streams whose manifest another identity key signed — this machine
    /// renewed its key since — to sign again ([`Writer::resign`]); kept in
    /// `streams.db` until the hub took each.
    resign: HashSet<StreamId>,
}

impl Sync {
    /// The sync task's state, from `streams.db` as the last run left it.
    fn new(files: &AgentFiles, source: Arc<dyn StreamSource>, signing: SigningKey, loopback: Arc<Loopback>, options: Options) -> Sync {
        let store = Store::open(files);
        // The plan the hub last told: the window holds across a restart.
        let plan: Option<HubPlan> = store.get_kv(PLAN_KEY).and_then(|p| serde_json::from_str(&p).ok());
        let streams2 = store.get_kv(naming::STREAMS2_KEY).is_some();
        let resign = manifests_to_resign(&store, &signing.verifying_key().to_bytes());
        let env = Scope::from_env();
        let mut sync = Sync {
            files: files.clone(),
            source,
            loopback,
            writer: Writer::new(store, signing),
            out: None,
            scope: Scope {
                days: retention::window_days(env.days, plan.as_ref()),
                ..env
            },
            env_days: env.days,
            plan,
            plan_fresh: false,
            freed: 0,
            retention_since: 0,
            streams2,
            migrate_within: droppen_base::env::var("DROPPEN_AGENT_MIGRATE_WITHIN_SECS")
                .and_then(|v| v.parse().ok())
                .map_or(naming::MIGRATE_WITHIN, Duration::from_secs),
            retry_at: HashMap::new(),
            watched: HashSet::new(),
            drafts: HashMap::new(),
            seen_sig: HashMap::new(),
            last_list: None,
            last_status: None,
            beats: HashMap::new(),
            budget: Budget::new(BACKFILL_BYTES_PER_SEC),
            cli: None,
            names: HashMap::new(),
            display_name: options.display_name,
            alarms: options.alarms,
            changes: options.changes,
            committed: options.committed,
            controllers: options.controllers,
            reencrypt: HashMap::new(),
            text: None,
            compact_now: HashSet::new(),
            held: HashMap::new(),
            compact_retry: HashMap::new(),
            resign,
        };
        sync.reencrypt = sync.writer.store.reencrypt_list().into_iter().collect();
        sync
    }

    async fn run(&mut self, mut rx: mpsc::UnboundedReceiver<Event>, cancel: CancellationToken) {
        let mut tick = tokio::time::interval(Duration::from_millis(500));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                event = rx.recv() => match event {
                    Some(event) => self.on_event(event).await,
                    None => return,
                },
                _ = tick.tick() => self.round().await,
                () = cancel.cancelled() => return,
            }
        }
    }

    fn send(&self, frame: Frame) {
        if let Some(out) = &self.out {
            let _ = out.send(frame);
        }
    }

    fn backing_off(&self, stream: &StreamId) -> bool {
        self.retry_at.get(stream).is_some_and(|t| Instant::now() < *t)
    }

    fn compact_backing_off(&self, stream: &StreamId, asked: bool) -> bool {
        self.compact_retry
            .get(stream)
            .is_some_and(|r| !(asked && r.deferred_for_storage) && Instant::now() < r.until)
    }

    /// Record a local compaction failure with exponential in-memory back-off up
    /// to [`COMPACT_RETRY_MAX`] and rate-limited `WARN` logging. Back-off state
    /// lives only in memory and resets on restart; this never writes
    /// `checkpoint_ms` to `streams.db` and never deletes the stream.
    fn note_compact_failure(&mut self, stream: StreamId, failure: CompactFailure) {
        let now = Instant::now();
        let prev = self.compact_retry.get(&stream).copied();
        let failures = prev.map_or(0, |r| r.failures).saturating_add(1);
        let wait = compact_retry_wait(failures);
        if matches!(failure, CompactFailure::StorageFull) {
            if failures == 1 {
                tracing::info!(
                    stream = %short(&stream),
                    "skipping routine archived rebase while account storage is full"
                );
            } else {
                tracing::debug!(
                    stream = %short(&stream),
                    failures,
                    retry_in_secs = wait.as_secs(),
                    "archived rebase still deferred while account storage is full"
                );
            }
            self.compact_retry.insert(
                stream,
                CompactRetry {
                    until: now + wait,
                    failures,
                    warned_capped: prev.is_some_and(|r| r.warned_capped),
                    warned_at: prev.map_or(now, |r| r.warned_at),
                    deferred_for_storage: true,
                },
            );
            return;
        }
        let capped = wait >= COMPACT_RETRY_MAX;
        let newly_capped = capped && !prev.is_some_and(|r| r.warned_capped);
        let due_warn = failures == 1 || newly_capped || prev.is_some_and(|r| now.duration_since(r.warned_at) >= COMPACT_WARN_EVERY);
        let warned_at = if due_warn {
            tracing::warn!(
                stream = %short(&stream),
                failures,
                retry_in_secs = wait.as_secs(),
                missing = failure.is_missing(),
                capped,
                error = %failure.reason(),
                "compaction failed; backing off"
            );
            now
        } else {
            tracing::debug!(
                stream = %short(&stream),
                failures,
                retry_in_secs = wait.as_secs(),
                missing = failure.is_missing(),
                error = %failure.reason(),
                "compaction still failing; backing off"
            );
            prev.map_or(now, |r| r.warned_at)
        };
        self.compact_retry.insert(
            stream,
            CompactRetry {
                until: now + wait,
                failures,
                warned_capped: capped || prev.is_some_and(|r| r.warned_capped),
                warned_at,
                deferred_for_storage: false,
            },
        );
    }

    /// Whether `stream`'s append refused with `quota` is still waiting.
    fn quota_waiting(&self, stream: &StreamId) -> bool {
        self.held.get(stream).is_some_and(|h| Instant::now() < h.until)
    }

    /// The hub refused `stream`'s written-ahead append with `quota`: it stays
    /// written ahead and goes again after [`quota_wait`]. Meanwhile what
    /// the hub already holds of the stream past its manifest is checkpointed
    /// — the hub takes a checkpoint whatever the account holds, and trims
    /// the records it covers after a grace — so the room the append waits
    /// for can come. Waiting alone, every stream that writes would keep its
    /// records uncovered, and an account at its limit would stay there.
    fn quota_refused(&mut self, stream: StreamId) {
        let Some(row) = self.writer.store.get(&stream).filter(|r| r.pending.is_some()) else {
            return;
        };
        let refusals = self.held.get(&stream).map_or(0, |h| h.refusals).saturating_add(1);
        let wait = quota_wait(refusals, rand::random());
        tracing::warn!(
            stream = %short(&stream),
            code = "quota",
            refusals,
            retry_in_secs = wait.as_secs(),
            "the hub refused a stream write"
        );
        self.held.insert(
            stream,
            Held {
                until: Instant::now() + wait,
                refusals,
            },
        );
        if row.tail_records > 0 {
            self.compact_now.insert(stream);
        }
    }

    /// Whether `row` is held for `quota` ([`Sync::quota_refused`]) and may be
    /// checkpointed anyway: its written-ahead append extends the position a
    /// compaction leaves unchanged, so it goes after one as it is. Not while
    /// the plan says the account's storage is full: the hub would refuse the
    /// checkpoint's new pages, and this refusal was that quota's. Nor while
    /// the stream backs off from another refusal (of a checkpoint the link
    /// took with it, tried again after the reconnect).
    fn may_compact_held(&self, row: &Row) -> bool {
        row.pending.is_some()
            && self.held.contains_key(&row.stream)
            && !self.writer.busy(&row.stream)
            && !self.backing_off(&row.stream)
            && !self.storage_full()
    }

    /// The account's storage is full, as the hub said on this connection
    /// (it says so after every write it refuses for that quota).
    fn storage_full(&self) -> bool {
        self.plan_fresh
            && self
                .plan
                .as_ref()
                .is_some_and(|p| p.storage_bytes.is_some_and(|limit| retention::usage_estimate(p, self.freed) >= limit))
    }
}

#[cfg(test)]
mod tests {
    use super::test_transcripts::{encode_fp, TestItems, TestTranscript};
    use super::*;

    /// Host identity renewal (§5.4): the writer remembers which key it signs
    /// with; started with another — a renewed key — every stream with a
    /// manifest is to be signed again, and that list outlives a restart
    /// until each is done.
    #[test]
    fn a_renewed_signing_key_marks_every_manifest_to_be_signed_again() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::at(&dir.path().join("streams.db"));
        let with = StreamId([1; 32]);
        let without = StreamId([2; 32]);
        store.create(
            &with,
            NewStream {
                kind: Kind::Session,
                source: "claude",
                id: "a",
                epoch: 0,
                name_epoch: None,
            },
            1,
        );
        store.create(
            &without,
            NewStream {
                kind: Kind::Session,
                source: "claude",
                id: "b",
                epoch: 0,
                name_epoch: None,
            },
            1,
        );
        store
            .commit_checkpoint(
                &with,
                Checkpoint {
                    epoch: 0,
                    next_seq: 2,
                    link: &[0; 32],
                    cursor: "c",
                    pages: &[],
                    state_bytes: 0,
                    rows: None,
                },
                1,
            )
            .unwrap();
        let (old, new) = ([7; 32], [8; 32]);
        assert!(manifests_to_resign(&store, &old).is_empty(), "the first key it signs with");
        assert!(manifests_to_resign(&store, &old).is_empty(), "the same key again");
        let marked = manifests_to_resign(&store, &new);
        assert_eq!(marked, HashSet::from([with]), "only the stream with a manifest");
        assert_eq!(manifests_to_resign(&store, &new), marked, "kept across a restart");
        save_resign(&store, &HashSet::new());
        assert!(manifests_to_resign(&store, &new).is_empty(), "done");
    }

    fn row(tail_records: u64, updated_ms: u64, tail_since_ms: Option<u64>, checkpoint_ms: Option<u64>) -> Row {
        Row {
            stream: StreamId([1; 32]),
            kind: Kind::Session,
            source: "claude".into(),
            id: "s".into(),
            epoch: 0,
            name_epoch: None,
            next_seq: tail_records,
            link: [0; 32],
            cursor: String::new(),
            pending: None,
            manifest_upto: None,
            pages: Vec::new(),
            tail_records,
            tail_bytes: 100,
            state_bytes: 1000,
            checkpoint_ms,
            tail_since_ms,
            updated_ms,
        }
    }

    /// The writer seals only under the newest epoch in `machine-keys.json`
    /// that the chain committed: whatever the file says, a key the chain has
    /// not committed is not used.
    #[test]
    fn only_keys_the_chain_committed_reach_the_writer() {
        let keys: BTreeMap<u32, zeroize::Zeroizing<[u8; 32]>> = [(0, [1u8; 32]), (1, [2; 32]), (5, [9; 32])]
            .into_iter()
            .map(|(e, k)| (e, zeroize::Zeroizing::new(k)))
            .collect();
        let check: KeyCheck = Arc::new(|epoch, key: &[u8; 32]| (epoch == 0 && key == &[1; 32]) || (epoch == 1 && key == &[2; 32]));
        let kept = committed_only(keys, &check);
        assert_eq!(
            kept.keys().copied().collect::<Vec<_>>(),
            vec![0, 1],
            "epoch 5 (a leftover) is not sealed under"
        );
        let dir = tempfile::tempdir().unwrap();
        let mut writer = Writer::new(Store::at(&dir.path().join("streams.db")), ed25519_dalek::SigningKey::from_bytes(&[3; 32]));
        for (epoch, key) in kept {
            writer.add_key(epoch, key);
        }
        assert_eq!(writer.current().map(|(e, _)| e), Some(1));
    }

    const DAY: u64 = retention::DAY_MS;

    /// `n` items of about 8 KB, the first `old` dated `old_ms`, the rest `new_ms`.
    fn dated_items(n: usize, old: usize, old_ms: u64, new_ms: u64) -> TestItems {
        TestItems::of(
            (0..n)
                .map(|i| {
                    let at = ms_iso(if i < old { old_ms } else { new_ms });
                    serde_json::json!({
                        "role": "assistant", "kind": "text", "text": format!("{i}:{}", "x".repeat(8000)),
                        "detail": null, "toolName": null, "meta": null, "isError": false, "question": null,
                        "timestamp": at, "truncated": false,
                    })
                })
                .collect(),
        )
    }

    /// The page refs a writer would keep for `plan` (a new page named
    /// `p<from>-<to>`, a window page `w<from>`).
    fn refs(plan: &Plan) -> Vec<PageRef> {
        plan.pages
            .iter()
            .map(|spec| match spec {
                PageSpec::Reuse(r) => r.clone(),
                PageSpec::New {
                    body,
                    from,
                    to,
                    fp,
                    last_ms,
                    window,
                } => PageRef {
                    hash: if *window { format!("w{from}") } else { format!("p{from}-{to}") },
                    from: *from,
                    to: *to,
                    fp: fp.clone(),
                    epoch: 0,
                    window: *window,
                    last_ms: *last_ms,
                    size: body.len() as u64,
                },
            })
            .collect()
    }

    fn kinds(plan: &Plan) -> Vec<String> {
        plan.pages
            .iter()
            .map(|p| match p {
                PageSpec::Reuse(r) => format!("reuse {}", r.hash),
                PageSpec::New { from, to, window: true, .. } => format!("window {from}..{to}"),
                PageSpec::New { from, to, .. } => format!("new {from}..{to}"),
            })
            .collect()
    }

    fn body_of(plan: &Plan, i: usize) -> Value {
        match &plan.pages[i] {
            PageSpec::New { body, .. } => serde_json::from_slice(body).unwrap(),
            PageSpec::Reuse(r) => panic!("page {i} is reused ({})", r.hash),
        }
    }

    /// Relay-and-plans §3.4.2: a long live session's checkpoint drops the
    /// pages all of whose entries are older than the window, keeps the rest
    /// as they were, and starts with a window-start page.
    #[test]
    fn a_long_live_session_drops_its_old_pages_and_starts_with_a_window_page() {
        let now = 100 * DAY;
        let old_ms = now - 20 * DAY;
        let path = std::path::Path::new("/tmp/long.jsonl");
        // 30 items, 0..20 three weeks old, 20..30 an hour old; 7 to a page.
        let transcript = TestTranscript::new(path, dated_items(30, 20, old_ms, now - 3_600_000));
        let chain = transcript.chain.0.clone();
        let mut r = row(0, 1, None, None);
        r.manifest_upto = Some(0);

        // Before any plan: the whole of it, no window page.
        let (plan, base) = session_plan(
            &r,
            &transcript,
            SessionPlanRequest {
                sig: "sig",
                start: 0,
                upto: 0,
                mode: SessionPlanMode::Rebase,
                cutoff: None,
                epoch: Some(0),
            },
        );
        assert_eq!(base, 0);
        assert_eq!(kinds(&plan), ["new 0..7", "new 7..14", "new 14..21", "new 21..28", "new 28..30"]);
        r.pages = refs(&plan);
        assert_eq!(r.pages[0].last_ms, Some(old_ms), "each page knows its newest entry");
        assert_eq!(r.pages[2].last_ms, Some(now - 3_600_000));
        assert!(retention::trim_due(&r, retention::trim_cutoff(Some(&plan_of(7)), now), 0, now));

        // A 7-day plan: the two pages wholly older go, the page holding item 20
        // stays whole (so the copy starts at 14), nothing kept is uploaded again.
        let cutoff = Some(now - 7 * DAY);
        let (plan, base) = session_plan(
            &r,
            &transcript,
            SessionPlanRequest {
                sig: "sig",
                start: 0,
                upto: 3,
                mode: SessionPlanMode::Compact,
                cutoff,
                epoch: Some(0),
            },
        );
        assert_eq!(base, 14);
        assert_eq!(
            kinds(&plan),
            ["window 14..14", "reuse p14-21", "reuse p21-28", "reuse p28-30", "new 30..30"]
        );
        let window = body_of(&plan, 0);
        assert_eq!(window["fromIndex"], 14);
        assert_eq!(window["endIndex"], 14);
        assert_eq!(window["items"], serde_json::json!([]));
        assert_eq!(window["base"], 14);
        assert_eq!(window["before"], ms_iso(old_ms), "the newest entry left out");
        assert_eq!(window["fp"], encode_fp(&chain[14]));
        assert_eq!(SessionCursor::parse(&plan.cursor).unwrap().start, 14);

        // The next checkpoint reuses the window page too; so does one without
        // a plan any more (the copy does not grow back by itself).
        r.pages = refs(&plan);
        for cutoff in [cutoff, None] {
            let (again, base) = session_plan(
                &r,
                &transcript,
                SessionPlanRequest {
                    sig: "sig",
                    start: 14,
                    upto: 3,
                    mode: SessionPlanMode::Compact,
                    cutoff,
                    epoch: Some(0),
                },
            );
            assert_eq!(base, 14);
            assert_eq!(kinds(&again)[..4], ["reuse w14", "reuse p14-21", "reuse p21-28", "reuse p28-30"]);
        }
        // A new epoch reuses nothing.
        let (other, _) = session_plan(
            &r,
            &transcript,
            SessionPlanRequest {
                sig: "sig",
                start: 14,
                upto: 3,
                mode: SessionPlanMode::Compact,
                cutoff,
                epoch: Some(1),
            },
        );
        assert!(other.pages.iter().all(|p| matches!(p, PageSpec::New { .. })));

        // A rebuild (or a first upload) trims to the item: the copy starts at 20.
        let (rebuilt, base) = session_plan(
            &r,
            &transcript,
            SessionPlanRequest {
                sig: "sig",
                start: 0,
                upto: 9,
                mode: SessionPlanMode::Rebase,
                cutoff,
                epoch: Some(0),
            },
        );
        assert_eq!(base, 20);
        assert_eq!(kinds(&rebuilt), ["window 20..20", "new 20..27", "new 27..30"]);
        assert_eq!(body_of(&rebuilt, 0)["base"], 20);
        assert_eq!(copy_start(&transcript.items, cutoff), (20, true));
        assert_eq!(copy_start(&transcript.items, None), (0, false));
        // A session all within the window is not touched.
        let young = TestTranscript::new(path, dated_items(10, 0, 0, now));
        let (plan, base) = session_plan(
            &r,
            &young,
            SessionPlanRequest {
                sig: "sig",
                start: 0,
                upto: 0,
                mode: SessionPlanMode::Rebase,
                cutoff,
                epoch: Some(0),
            },
        );
        assert_eq!(base, 0);
        assert!(!kinds(&plan).iter().any(|k| k.starts_with("window")));
    }

    fn plan_of(days: u64) -> HubPlan {
        HubPlan {
            plan: "free".into(),
            retention_days: days,
            storage_bytes: None,
            usage_bytes: 0,
            machine_usage_bytes: None,
            grace_until_ms: None,
            received_ms: 0,
        }
    }

    #[test]
    fn tails_are_compacted_when_big_idle_old_or_asked_for() {
        let min = 60_000;
        let when = Compaction {
            records: 128,
            every: COMPACT_EVERY,
            idle: COMPACT_IDLE,
            oldest: COMPACT_OLDEST,
        };
        let now = 100 * min;
        // A small tail written to a minute ago: not yet.
        assert!(!when.due(&row(3, now - min, Some(now - 2 * min), None), now, false));
        // Idle five minutes.
        assert!(when.due(&row(3, now - 5 * min, Some(now - 6 * min), None), now, false));
        // Busy, but its oldest record is half an hour old.
        assert!(when.due(&row(3, now - 1000, Some(now - 30 * min), None), now, false));
        // Big.
        assert!(when.due(&row(128, now, Some(now), None), now, false));
        // Not twice within a minute (a failing checkpoint is not retried every tick)…
        assert!(!when.due(&row(3, now - 5 * min, Some(now - 6 * min), Some(now - 1000)), now, false));
        // …unless the hub refused an append for it.
        assert!(when.due(&row(3, now, Some(now), Some(now - 1000)), now, true));
        // Nothing to compact.
        assert!(!when.due(&row(0, now - 60 * min, None, None), now, false));
    }
}
