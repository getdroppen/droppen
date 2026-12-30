//! Status receipts: Droppen telling a session how another one stopped.
//!
//! A session started with `start_session` has a `reportTo`, the session waiting
//! to hear back from it. Hearing back used to be the started session's job, and
//! one that stopped on an error, ran out of quota, lost its process or simply
//! forgot left whoever waited on it waiting for ever. Droppen now says so
//! itself. Every session watching another gets one short
//! `<cross-session-message from="droppen" kind="status">` when the watched one
//!
//! * ends a turn with nothing left to run (`turn_end`) — for a `reportTo`, once
//!   everything it started has settled too (`poll::StatusPoller::report_up_ready`);
//! * stops on an error: API error, usage or quota limit, auth, rate limit, a
//!   dead process (`error`) — unless Droppen moved it to another account and
//!   it carries on there;
//! * loses its process while it still had work in flight (`exit`) — an idle
//!   process closed for being idle, a process restarted under the same
//!   session handle (Turbo's `session/load`), and an archived session's
//!   process are not news;
//! * has been waiting on a permission prompt or a question past the watcher's
//!   threshold — per-session `waitingAfterSeconds`, else the watcher's `"*"`
//!   `waitingAfterSeconds`, else `[agents] status_waiting_threshold_minutes`
//!   (legacy `status_waiting_minutes`, default 5; `0` disables the default,
//!   while subscriptions with an explicit `waitingAfterSeconds` still fire).
//!
//! The receipt travels the ordinary delivery path, so it wakes the receiver
//! exactly as a cross-session message does.
//!
//! Who watches a session ([`store::watchers`]):
//!
//! * its `reportTo`, for every event, when the session was started by this
//!   version without `statusReceipts: false`, and unless the `reportTo` turned
//!   its receipts off (`set_status_receipts`). `reportTo` may name any owned
//!   session: the same reach `send_message` has;
//! * every session that asked with `subscribe_status` for this session, for
//!   exactly the events it named, every time. That includes a `reportTo`: what
//!   it subscribes to replaces the default, and an empty list mutes that one
//!   session;
//! * every session that asked with `subscribe_status` using `target: "*"`, for
//!   `waiting`, `error` or `exit` (never `turn_end`) across all Droppen-driven
//!   sessions it can `read_session` (including sessions created later, never
//!   itself). Wildcard events combine additively with per-session and
//!   `reportTo` watches, each receiver gets at most one receipt per event even
//!   when matched through multiple roles, and archived wildcard subscribers are
//!   skipped while archived (retained on disk so unarchiving resumes delivery).
//!
//! # Settled `turn_end`s
//!
//! A `reportTo` hears that a session's turn ended only when the session is idle
//! *and* every session it waits for has settled. It waits for the sessions
//! reporting to it that it started, messaged or heard a receipt from within
//! [`DEPTH_FADES_AFTER`] (`poll::StatusPoller::children_of`); one it has not touched since is
//! stale and does not count. Settled is: out of a turn, nothing queued, no
//! input on its way, and no held `turn_end` of its own — or blocked on a
//! permission prompt or a question, which only a person ends. Background work
//! alone (a dev server, a background shell) never holds anything.
//!
//! Until then the `turn_end` is held ([`Tracker::held`], and on disk); a later
//! turn replaces it, and it goes once a child settles, at a look of
//! [`tick`]'s, or — the liveness bound — when it has been held for
//! [`StatusReceipts::hold_cap`] (`[agents] status_turn_end_hold_minutes`,
//! falling back to legacy `status_waiting_minutes`, default 5), counted from
//! the first of the turn_ends it replaced. A
//! `turn_end` therefore reaches its `reportTo` at most the hold cap plus one
//! [`POLL_INTERVAL`] after it was first held, marked `held` and
//! `busy-children` when the cap sent it; a receiver that cannot take it yet
//! adds at most the [`RETRY_AFTER`] schedule. So a Leader that hands its
//! Worker five quick tasks one after another tells its Inbox once, after the
//! last. Errors, exits and waits are never held.
//!
//! # What bounds receipts
//!
//! A receipt is no hop of any session's: it neither reads nor moves a hop
//! streak ([`super::AgentsBus::reserve_receipt`]). Every turn is instead read
//! by the inputs that really drove it — a person's message, an agent's
//! message, a receipt ([`Input`]) — and
//!
//! * a receipt about a turn never goes to a session whose receipt that turn
//!   consumed: no direct echo;
//! * every receipt and every agent message carries an *automation depth*: a
//!   turn's is the deepest of its inputs, its receipts carry one more, and its
//!   agent messages carry the same. A person's message resets it to 0, and it
//!   fades after the hop streak's idle window. A receipt past
//!   `[agents] status_receipt_max_depth` (default 100) is not delivered; its
//!   receiver gets one `loop_limit` notice for the chain instead, and a turn that
//!   notice drives sends no receipts.
//!
//! So in a cycle of sessions that wake each other with receipts and messages
//! and no person in it, the receipts stop after at most `max_depth`, each pair
//! at most six a minute; with the depth off (`0`), only that rate holds them.
//! The agent messages in it are held only by each pair's rate of six a minute
//! ([`super::bus`]): no depth and no hop count stops them.
//!
//! # One receipt per state
//!
//! A turn's end is keyed by the transcript's length, which every turn moves, so
//! the same ending reported twice is sent once; a pending prompt once per
//! request and receiver; an exit once per process, and not at all when the
//! failed turn just said the process died. A key is written once its receipt is
//! settled — handed over, refused for good, or out of its bounded retries
//! ([`RETRY_AFTER`]) — never while it is held, and never over a newer one.
//!
//! Nothing is lost to a restart: the keys, the held `turn_end`s (with their
//! depth and hold start) and the receipts still being handed over are on disk
//! ([`droppen_instance::db::scope::AGENT_STATUS_LAST`],
//! [`droppen_instance::db::scope::AGENT_STATUS_PENDING`]), and [`restore`] takes them
//! up at the next start. Delivery is at least once by design: a receipt cut
//! off mid-retry, or handed over just before its row was cleared, may go again
//! then. A restored hold goes at the next look marked `held="restored"`, since
//! the restart forgot which sessions it waited for. The depth of a chain still
//! under way is not kept: a restart starts its sessions' chains afresh.
//!
//! Turn ends come from the drivers' [`droppen_provider::Alerts::turn`] ([`alerts`] wraps the push
//! alerts and hands every call on unchanged); account moves from
//! [`droppen_provider::Alerts::rotation`]. Exits, waits and settling have no alert: [`watch`]
//! looks every [`POLL_INTERVAL`].

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use droppen_base::time::now_ms;
use droppen_http::config::AgentsSettings;
use droppen_sessions::account::{LimitClass, RotationOutcome, RotationTrigger};
use droppen_sessions::attention::seen::key_of;
use droppen_sessions::{InjectionRunState, ResidentInfo, Source};

mod api;
mod delivery;
mod poll;
mod store;

pub use api::{
    alerts, restore, set_agent_status_receipts, subscribe_agent_status, watch, StatusReceiptsBody, StatusReceiptsResponse, SubscribeStatusBody,
    SubscribeStatusResponse, AGENTS_STATUS_RECEIPTS_PATH, AGENTS_STATUS_SUBSCRIBE_PATH, WILDCARD_TARGET,
};
pub(crate) use poll::outstanding;
pub use poll::{tick, turn_ended};
pub use store::set_receipts;

pub(super) use api::note_bus_input;
pub(super) use poll::{adopt, archived};
pub(super) use store::is_reserved_name;

use store::{Held, Watching, Wildcard};

/// How often [`watch`] looks for exits, long waits and settled `turn_end`s.
pub const POLL_INTERVAL: Duration = Duration::from_secs(10);
/// Shortest per-subscription `waiting` threshold in seconds (matches [`POLL_INTERVAL`]).
pub const MIN_WAITING_AFTER_SECONDS: u32 = 10;
/// Longest per-subscription `waiting` threshold in seconds (24 hours, matching
/// [`droppen_http::config::MAX_AGENT_STATUS_MINUTES`]).
pub const MAX_WAITING_AFTER_SECONDS: u32 = droppen_http::config::MAX_AGENT_STATUS_MINUTES * 60;
/// What a receipt says it is from: not a session, so never a ref.
pub const STATUS_SENDER: &str = "droppen";
/// When a receipt that could not be handed over is tried again, after the first
/// try: bounded, about a minute and a half in all, which outlasts a pair's rate
/// window.
pub const RETRY_AFTER: [Duration; 4] = [
    Duration::from_secs(2),
    Duration::from_secs(10),
    Duration::from_secs(30),
    Duration::from_secs(60),
];
/// How long a failed turn's limit waits for the account rotation to say whether
/// the session moved on ([`droppen_provider::Alerts::rotation`] follows the turn's alert).
pub const ROTATION_GRACE: Duration = Duration::from_secs(10);
/// How long an automation depth lasts with nothing new: the hop streak's own
/// idle window.
pub const DEPTH_FADES_AFTER: Duration = Duration::from_secs(10 * 60);
/// How often the rotation wait looks.
const ROTATION_POLL: Duration = Duration::from_millis(50);
/// How long after a failed turn reported a dead process the exit it leaves is
/// taken as the same news.
const EXIT_ECHO_WINDOW_MS: i64 = 60_000;
/// How long after `archive_session` interrupts a turn that turn's end is
/// taken as the archive's doing ([`StatusReceipts::archiving`]).
const ARCHIVE_ECHO: Duration = Duration::from_secs(60);
/// How long a turn that ended before anyone watched its session is kept for the
/// lineage that is about to land ([`adopt`]).
const UNCLAIMED_TTL: Duration = Duration::from_secs(120);
/// How many such turns are kept at most.
const UNCLAIMED_MAX: usize = 256;
/// How long an account move is remembered for the failed turn it answers.
const ROTATION_TTL: Duration = Duration::from_secs(10 * 60);
/// How long an input may wait for a turn to take it while its session shows no
/// work at all before it is taken as consumed: the safety net under the input
/// record, so a lost record cannot hold a `turn_end` for ever.
const STALE_INPUT: Duration = Duration::from_secs(120);
/// How long after a turn ended its end may still be on its way to being told:
/// a failed one waits [`ROTATION_GRACE`] for the account rotation, which may
/// carry the session on. [`outstanding`] counts the session as at work until
/// then.
const TELLING: Duration = Duration::from_secs(20);
/// How many inputs a session keeps on record at most.
const INPUTS_MAX: usize = 256;
/// Every how many looks the watch rows of deleted sessions are checked.
const PRUNE_EVERY_TICKS: u64 = 30;
/// Every how many looks the watch index is rebuilt anyway, writes aside.
const INDEX_REFRESH_TICKS: u64 = 6;
/// How far up a `reportTo` chain a settled session's news is carried at once.
const ANCESTORS_MAX: usize = 16;
/// Characters of an error or a prompt a receipt carries.
const DETAIL_CHARS: usize = 200;
/// How much of the first line of what a session last said a receipt carries.
const LAST_LINE_CHARS: usize = 140;

// ------------------------------------------------------------------ events

/// One kind of status change a session can be told about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatusEvent {
    /// A turn ended and nothing is queued behind it.
    TurnEnd,
    /// A turn stopped on an error.
    Error,
    /// The session's process went away with work still in flight.
    Exit,
    /// A permission prompt or a question has been pending past the threshold.
    Waiting,
    /// Droppen stopped passing receipts on to this session: the chain reached
    /// `status_receipt_max_depth`. Sent, never subscribed to.
    LoopLimit,
}

impl StatusEvent {
    /// Every event a session can subscribe to, the default set a `reportTo` receives.
    pub const ALL: [StatusEvent; 4] = [StatusEvent::TurnEnd, StatusEvent::Error, StatusEvent::Exit, StatusEvent::Waiting];

    /// The name the tools and the envelope use.
    pub const fn as_str(self) -> &'static str {
        match self {
            StatusEvent::TurnEnd => "turn_end",
            StatusEvent::Error => "error",
            StatusEvent::Exit => "exit",
            StatusEvent::Waiting => "waiting",
            StatusEvent::LoopLimit => "loop_limit",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        StatusEvent::ALL.into_iter().find(|event| event.as_str() == raw.trim())
    }

    /// Whether this event may be subscribed to with `target: "*"`.
    /// `turn_end` is excluded because wildcard `turn_end` chains across three
    /// or more subscribers would wake each other until `max_depth`.
    pub(super) const fn allowed_for_wildcard(self) -> bool {
        matches!(self, StatusEvent::Error | StatusEvent::Exit | StatusEvent::Waiting)
    }
}

/// What a failed turn stopped on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ErrorKind {
    UsageLimit,
    RateLimit,
    Auth,
    ApiError,
    ProcessExit,
    Interrupted,
    Failed,
}

impl ErrorKind {
    const fn as_str(self) -> &'static str {
        match self {
            ErrorKind::UsageLimit => "usage_limit",
            ErrorKind::RateLimit => "rate_limit",
            ErrorKind::Auth => "auth",
            ErrorKind::ApiError => "api_error",
            ErrorKind::ProcessExit => "process_exit",
            ErrorKind::Interrupted => "interrupted",
            ErrorKind::Failed => "failed",
        }
    }
}

/// Which [`ErrorKind`] a failed turn's text describes, and the limit class
/// behind it when it is a limit.
///
/// A limit is read by [`droppen_accounts::limits::classify`], the reading the
/// account rotation acts on, and wins over a death: a CLI that printed "you've
/// hit your limit" and exited stopped on the limit. Interruptions come first,
/// because a stop someone asked for is not a failure of the session's; a turn
/// its driver says was stopped ([`TurnEnded::interrupted`]) is one before any
/// text is read.
fn classify_error(text: &str) -> (ErrorKind, Option<LimitClass>) {
    let lower = text.to_lowercase();
    if lower.starts_with("interrupted") {
        return (ErrorKind::Interrupted, None);
    }
    if let Some(class) = droppen_accounts::limits::classify(text, None) {
        let kind = match class {
            LimitClass::Rate => ErrorKind::RateLimit,
            LimitClass::Auth => ErrorKind::Auth,
            _ => ErrorKind::UsageLimit,
        };
        return (kind, Some(class));
    }
    // The drivers' own words for a process that went: "claude exited with code
    // 3", "claude was sigkill", "claude died and could not be restarted",
    // "codex exited with …", "<agent> exited".
    if lower.contains("exited") || lower.contains("died") || lower.contains(" was sig") {
        return (ErrorKind::ProcessExit, None);
    }
    if lower.contains("api error") || lower.contains("api_error") {
        return (ErrorKind::ApiError, None);
    }
    (ErrorKind::Failed, None)
}

// ------------------------------------------------------------------ inputs

/// What an input to a session was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputKind {
    /// A person's message, or a person answering a question: depth 0.
    User,
    /// An agent's message, start or answer, or a plugin's message.
    Bus,
    /// A status receipt.
    Receipt,
    /// A `loop_limit` notice: the turn it drives sends no receipts.
    LoopLimit,
}

/// One input handed to a session, kept until a turn takes it.
#[derive(Debug, Clone)]
struct Input {
    /// The queue id it travels as, when it has one.
    qid: Option<String>,
    /// Droppen's own handle on it, to take it back when it was not handed over.
    token: u64,
    kind: InputKind,
    /// The receipt's subject, for a receipt.
    from: Option<String>,
    depth: u32,
    at: Instant,
}

/// What Droppen knows of one session's inputs and depth.
#[derive(Debug, Default)]
struct Track {
    /// Inputs handed over and not yet taken by a turn's end.
    inputs: Vec<Input>,
    /// The depth of its last turn, and when that turn ended.
    last_depth: Option<(u32, Instant)>,
    /// When it was last sent a `loop_limit` notice: one per chain.
    loop_limited: Option<Instant>,
}

impl Track {
    /// Whether an input is on its way to the session, or its last turn ended
    /// so lately that its end may not have been told yet ([`TELLING`]).
    fn stirring(&self, now: Instant) -> bool {
        self.inputs.iter().any(|input| now.saturating_duration_since(input.at) < STALE_INPUT)
            || self.last_depth.is_some_and(|(_, at)| now.saturating_duration_since(at) < TELLING)
    }

    fn faded_depth(&self, now: Instant) -> u32 {
        self.last_depth
            .filter(|(_, at)| now.saturating_duration_since(*at) < DEPTH_FADES_AFTER)
            .map_or(0, |(depth, _)| depth)
    }

    /// The depth of the turn under way: its inputs' (those no longer queued),
    /// else the last turn's.
    fn current_depth(&self, queued: &HashSet<String>, now: Instant) -> u32 {
        let open: Vec<&Input> = self
            .inputs
            .iter()
            .filter(|input| input.qid.as_ref().is_none_or(|qid| !queued.contains(qid)))
            .collect();
        if open.iter().any(|input| input.kind == InputKind::User) {
            return 0;
        }
        open.iter().map(|input| input.depth).max().unwrap_or_else(|| self.faded_depth(now))
    }
}

/// What drove a turn, from the inputs it took.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Drove {
    depth: u32,
    user: bool,
    loop_limit: bool,
    /// The subjects whose receipts it took: none of its receipts goes back to them.
    receipts_from: BTreeSet<String>,
}

// ------------------------------------------------------------------ engine

/// What the receipts remember between events, one per [`crate::Drive`].
pub struct StatusReceipts {
    tracker: Mutex<Tracker>,
    settings: Mutex<Settings>,
    /// The server's shutdown; see [`watch`].
    cancel: OnceLock<CancellationToken>,
}

#[derive(Debug, Clone)]
struct Settings {
    waiting_after: Option<Duration>,
    hold_cap: Duration,
    max_depth: Option<u32>,
    rotation_grace: Duration,
    retry_after: Vec<Duration>,
}

impl Default for StatusReceipts {
    fn default() -> Self {
        let defaults = AgentsSettings::default();
        Self {
            tracker: Mutex::new(Tracker::default()),
            settings: Mutex::new(Settings {
                waiting_after: defaults.status_waiting_after(),
                hold_cap: defaults.status_turn_end_hold_cap(),
                max_depth: defaults.status_receipt_max_depth(),
                rotation_grace: ROTATION_GRACE,
                retry_after: RETRY_AFTER.to_vec(),
            }),
            cancel: OnceLock::new(),
        }
    }
}

/// Cached watch index [`tick`] reads between writes and periodic refreshes.
#[derive(Clone, Default)]
struct WatchIndex {
    watching: Arc<Watching>,
    /// All persisted wildcard rows (including archived subscribers), kept so
    /// [`tick`] detects archive/unarchive transitions without re-reading SQLite.
    raw_wildcard: Wildcard,
    /// Non-archived wildcard subscribers currently merged into `watching`.
    active_wildcard: Arc<Wildcard>,
    built: u64,
}

#[derive(Default)]
struct Tracker {
    /// Watched sessions that had a process at the last look, and whether it
    /// had work in flight then.
    alive: HashMap<String, bool>,
    /// Monotonic sequence bumped whenever a turn closes cleanly (no remaining
    /// work), paired with `last_settled` so an in-flight `tick()` that read
    /// `busy = true` before the turn closed cannot overwrite the settled state
    /// back to `true` with its stale snapshot.
    turn_seq: u64,
    /// Per-subject `turn_seq` at the latest clean turn settlement.
    last_settled: HashMap<String, u64>,
    /// Turns that ended before per-session lineage landed, by session: a
    /// spawned session's first turn can end before `start_session` has written
    /// its lineage down ([`adopt`]). Also remembers receivers already notified
    /// (for example via wildcard subscriptions) so `adopt` does not duplicate.
    unclaimed: HashMap<String, (Instant, TurnEnded, HashSet<String>)>,
    /// Receipts being handed over or retried, by `<subject>|<state>`.
    in_flight: HashSet<String>,
    /// The last limit-driven account decision of each session.
    rotations: HashMap<String, Rotated>,
    /// Every session's inputs and depth.
    sessions: HashMap<String, Track>,
    /// `turn_end`s held for a `reportTo` until the subject's children settle,
    /// at most [`StatusReceipts::hold_cap`]; on disk too ([`droppen_instance::db::scope::AGENT_STATUS_PENDING`]).
    held: HashMap<String, Held>,
    /// Parent -> the sessions it started, messaged, or heard a receipt from,
    /// and when (epoch milliseconds): the children whose settling it waits for.
    links: HashMap<String, HashMap<String, i64>>,
    /// How many checks in a row found a watched session or subscriber gone.
    misses: HashMap<String, u32>,
    /// The watch index [`tick`] reads, and the look it was built at.
    index: Option<WatchIndex>,
    /// How many looks [`tick`] has taken.
    ticks: u64,
    /// The last input token handed out.
    tokens: u64,
    /// Sessions a forced `archive_session` is stopping: the session that asked,
    /// and when.
    archiving: HashMap<String, (String, Instant)>,
}

impl Tracker {
    /// Update `alive` for a turn that just closed. When no work remains, also
    /// bump `turn_seq` / `last_settled` so any concurrent `tick()` snapshot
    /// captured before this turn closed cannot clobber `alive` back to `true`.
    fn note_turn_ended(&mut self, subject: String, has_resident: bool, busy: bool, only_if_tracked: bool) {
        if !busy {
            self.turn_seq = self.turn_seq.wrapping_add(1);
            self.last_settled.insert(subject.clone(), self.turn_seq);
        }
        if only_if_tracked && !self.alive.contains_key(&subject) {
            return;
        }
        if has_resident {
            self.alive.insert(subject, busy);
        } else if !busy {
            self.alive.remove(&subject);
        }
    }

    /// Increment or clear the consecutive-miss counter for `key`.
    pub(super) fn count_miss(&mut self, key: &str, gone: bool) -> u32 {
        if gone {
            let misses = self.misses.entry(key.to_string()).or_default();
            *misses += 1;
            *misses
        } else {
            self.misses.remove(key);
            0
        }
    }

    fn stash(&mut self, subject: String, ended: TurnEnded, notified: HashSet<String>, now: Instant) {
        self.unclaimed.retain(|_, (at, _, _)| now.saturating_duration_since(*at) < UNCLAIMED_TTL);
        if self.unclaimed.len() >= UNCLAIMED_MAX {
            if let Some(oldest) = self.unclaimed.iter().min_by_key(|(_, (at, _, _))| *at).map(|(key, _)| key.clone()) {
                self.unclaimed.remove(&oldest);
            }
        }
        self.unclaimed.insert(subject, (now, ended, notified));
    }

    /// Record an input of `kind` as handed to `session`; its token back.
    fn note_input(&mut self, session: &str, qid: Option<&str>, kind: InputKind, from: Option<&str>, depth: u32) -> u64 {
        self.tokens += 1;
        let token = self.tokens;
        let track = self.sessions.entry(session.to_string()).or_default();
        if kind == InputKind::User {
            track.loop_limited = None;
        }
        if track.inputs.len() >= INPUTS_MAX {
            track.inputs.remove(0);
        }
        track.inputs.push(Input {
            qid: qid.map(str::to_owned),
            token,
            kind,
            from: from.map(str::to_owned),
            depth,
            at: Instant::now(),
        });
        token
    }

    fn forget_token(&mut self, session: &str, token: u64) {
        if let Some(track) = self.sessions.get_mut(session) {
            track.inputs.retain(|input| input.token != token);
        }
    }

    /// `parent` handed `child` work, or heard back from it.
    fn link(&mut self, parent: &str, child: &str) {
        if parent == child {
            return;
        }
        self.links.entry(parent.to_string()).or_default().insert(child.to_string(), now_ms());
    }

    /// A turn of `session`'s ended with `queued` still waiting: what drove it,
    /// from the inputs it took, which are forgotten.
    fn close_turn(&mut self, session: &str, queued: &HashSet<String>, now: Instant) -> Drove {
        let track = self.sessions.entry(session.to_string()).or_default();
        let (taken, waiting): (Vec<Input>, Vec<Input>) = std::mem::take(&mut track.inputs)
            .into_iter()
            .partition(|input| input.qid.as_ref().is_none_or(|qid| !queued.contains(qid)));
        track.inputs = waiting;
        let user = taken.iter().any(|input| input.kind == InputKind::User);
        let depth = if user {
            0
        } else {
            taken.iter().map(|input| input.depth).max().unwrap_or_else(|| track.faded_depth(now))
        };
        track.last_depth = Some((depth, now));
        if user {
            track.loop_limited = None;
        }
        Drove {
            depth,
            user,
            loop_limit: taken.iter().any(|input| input.kind == InputKind::LoopLimit),
            receipts_from: taken
                .iter()
                .filter(|input| input.kind == InputKind::Receipt)
                .filter_map(|input| input.from.clone())
                .collect(),
        }
    }
}

/// How a turn ended, as the driver said, and what drove it.
#[derive(Debug, Clone)]
struct TurnEnded {
    outcome: InjectionRunState,
    error: Option<String>,
    /// The driver said the turn ended because it was asked to stop, whatever
    /// `error` says ([`droppen_provider::Alerts::turn`]).
    interrupted: bool,
    /// The session's resident in the driver's snapshot taken as the turn closed.
    resident: Option<ResidentInfo>,
    /// When the driver said so.
    at: Instant,
    /// The same, epoch milliseconds.
    at_ms: i64,
    drove: Drove,
}

/// A limit-driven account decision ([`droppen_provider::Alerts::rotation`]).
#[derive(Debug, Clone)]
struct Rotated {
    at: Instant,
    /// The session moved to another account and carries on there.
    switched: bool,
    /// The notice the session shows.
    text: String,
}

impl StatusReceipts {
    /// Apply `[agents]` status-receipt settings (`status_waiting_threshold_minutes`,
    /// `status_turn_end_hold_minutes`, legacy `status_waiting_minutes`, and
    /// `status_receipt_max_depth`).
    pub fn configure(&self, settings: &AgentsSettings) {
        let max = droppen_http::config::MAX_AGENT_STATUS_MINUTES;
        for (key, value) in settings.clamped_status_minutes() {
            tracing::warn!(
                key,
                value,
                max,
                "agents: [agents] {key} ({value}) exceeds maximum; clamping to {max} minutes"
            );
        }
        let mut held = self.settings.lock().unwrap_or_else(|e| e.into_inner());
        held.waiting_after = settings.status_waiting_after();
        held.hold_cap = settings.status_turn_end_hold_cap();
        held.max_depth = settings.status_receipt_max_depth();
    }

    /// Default wait before a `waiting` receipt; `None` disables default
    /// `waiting` receipts while explicit per-subscription thresholds still fire.
    pub fn set_waiting_after(&self, after: Option<Duration>) {
        self.settings.lock().unwrap_or_else(|e| e.into_inner()).waiting_after = after;
    }

    /// The deepest receipt chain passed on; `None` leaves only the rate limit.
    pub fn set_max_depth(&self, max: Option<u32>) {
        self.settings.lock().unwrap_or_else(|e| e.into_inner()).max_depth = max;
    }

    /// Shorten the waits a test cannot sit through: the rotation's grace and
    /// the retry schedule.
    #[cfg(test)]
    pub(crate) fn set_timings(&self, rotation_grace: Duration, retry_after: Vec<Duration>) {
        let mut settings = self.settings.lock().unwrap_or_else(|e| e.into_inner());
        settings.rotation_grace = rotation_grace;
        settings.retry_after = retry_after;
    }

    /// Make the last turn of `session` have ended `age` earlier, for a test.
    #[cfg(test)]
    pub(crate) fn age_turn(&self, session: &str, age: Duration) {
        if let Some((_, at)) = self.tracker().sessions.get_mut(session).and_then(|track| track.last_depth.as_mut()) {
            *at = at.checked_sub(age).expect("the clock goes back that far");
        }
    }

    /// Make `parent`'s link to `child` as old as `age`, for a test.
    #[cfg(test)]
    pub(crate) fn age_link(&self, parent: &str, child: &str, age: Duration) {
        if let Some(at) = self.tracker().links.get_mut(parent).and_then(|children| children.get_mut(child)) {
            *at -= i64::try_from(age.as_millis()).unwrap_or(i64::MAX);
        }
    }

    /// The `qid`s of the inputs noted for `session` that no turn's end has
    /// taken yet, for a test.
    #[cfg(test)]
    pub(crate) fn inputs_waiting(&self, session: &str) -> Vec<Option<String>> {
        self.tracker()
            .sessions
            .get(session)
            .map(|track| track.inputs.iter().map(|input| input.qid.clone()).collect())
            .unwrap_or_default()
    }

    /// Of the same inputs, how deep in a chain each is and whether it is a
    /// person's, for a test.
    #[cfg(test)]
    pub(crate) fn chains_waiting(&self, session: &str) -> Vec<(u32, bool)> {
        let tracker = self.tracker();
        let inputs = tracker.sessions.get(session).map(|track| track.inputs.iter());
        inputs
            .into_iter()
            .flatten()
            .map(|input| (input.depth, input.kind == InputKind::User))
            .collect()
    }

    /// Have the turn `session` ended just now be `depth` deep, for a test.
    #[cfg(test)]
    pub(crate) fn turn_was(&self, session: &str, depth: u32) {
        self.tracker().sessions.entry(session.to_string()).or_default().last_depth = Some((depth, Instant::now()));
    }

    /// The longest a `turn_end` is held for the sessions its subject started:
    /// `[agents] status_turn_end_hold_minutes` (falling back to legacy
    /// `status_waiting_minutes`, default 5).
    pub fn hold_cap(&self) -> Duration {
        self.settings().hold_cap
    }

    /// A limit ended a turn of `subject`'s, and the account rotation decided
    /// what becomes of it.
    pub fn note_rotation(&self, subject: &str, outcome: RotationOutcome, trigger: RotationTrigger, text: &str) {
        if trigger != RotationTrigger::Limit {
            return;
        }
        let now = Instant::now();
        let mut tracker = self.tracker();
        tracker
            .rotations
            .retain(|_, rotated| now.saturating_duration_since(rotated.at) < ROTATION_TTL);
        tracker.rotations.insert(
            subject.to_string(),
            Rotated {
                at: now,
                switched: outcome == RotationOutcome::Switched,
                text: text.to_string(),
            },
        );
    }

    /// A person is sending session `(source, id)` a message (`qid`, when it
    /// has one) or answering its question: a new chain, at depth 0. Noted
    /// before it is handed over; the token takes it back if it is not.
    pub fn note_user_input(&self, source: Source, id: &str, qid: Option<&str>) -> u64 {
        self.tracker().note_input(&key_of(source, id), qid, InputKind::User, None, 0)
    }

    /// A droppen.app plugin is sending session `(source, id)` a message: no
    /// person, so no new chain — the session's own depth carries on.
    pub fn note_plugin_input(&self, source: Source, id: &str, qid: Option<&str>) -> u64 {
        let session = key_of(source, id);
        let mut tracker = self.tracker();
        let depth = tracker.sessions.get(&session).map_or(0, |track| track.faded_depth(Instant::now()));
        tracker.note_input(&session, qid, InputKind::Bus, None, depth)
    }

    /// An input noted for `(source, id)` was not handed over after all.
    pub fn forget_token(&self, source: Source, id: &str, token: u64) {
        self.tracker().forget_token(&key_of(source, id), token);
    }

    /// A queued message `qid` of `session`'s was withdrawn before it ran.
    pub fn forget_input(&self, session: &str, qid: &str) {
        if let Some(track) = self.tracker().sessions.get_mut(session) {
            track.inputs.retain(|input| input.qid.as_deref() != Some(qid));
        }
    }

    /// A forced `archive_session` from session `by` is about to interrupt
    /// `subject`'s turn: that turn's end is no news to `by`, who asked for it.
    pub(super) fn archiving(&self, subject: &str, by: &str) {
        let now = Instant::now();
        let mut tracker = self.tracker();
        tracker.archiving.retain(|_, (_, at)| now.saturating_duration_since(*at) < ARCHIVE_ECHO);
        tracker.archiving.insert(subject.to_string(), (by.to_string(), now));
    }

    /// The session whose forced archive interrupted `subject`'s turn just now.
    fn archived_by(&self, subject: &str) -> Option<String> {
        let now = Instant::now();
        self.tracker()
            .archiving
            .get(subject)
            .filter(|(_, at)| now.saturating_duration_since(*at) < ARCHIVE_ECHO)
            .map(|(by, _)| by.clone())
    }

    /// Who watches what changed on disk: the next look rebuilds the index.
    pub fn invalidate(&self) {
        self.tracker().index = None;
    }

    /// Populate the cached watch index so tests can assert [`StatusReceipts::invalidate`] clears it.
    #[cfg(any(test, feature = "test-support"))]
    pub fn seed_cached_index_for_test(&self) {
        self.tracker().index = Some(WatchIndex::default());
    }

    /// Whether the watch index cache is currently populated.
    #[cfg(any(test, feature = "test-support"))]
    pub fn has_cached_index_for_test(&self) -> bool {
        self.tracker().index.is_some()
    }

    fn settings(&self) -> Settings {
        self.settings.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn tracker(&self) -> std::sync::MutexGuard<'_, Tracker> {
        self.tracker.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether the server is shutting down: nothing more is handed over.
    fn stopping(&self) -> bool {
        self.cancel.get().is_some_and(CancellationToken::is_cancelled)
    }
}

#[cfg(test)]
use super::store::AgentSessionMeta;
#[cfg(test)]
use delivery::{first_line, one_line, short_duration, Facts, HeldFor, LoopLimited, Notice};
#[cfg(test)]
use store::{effective_waiting_after, watchers, LastReceipt, WatchRow, Watcher, WildcardSub};

#[cfg(test)]
mod tests;
