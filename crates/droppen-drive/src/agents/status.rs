//! Status receipts: Droppen telling a session how another one stopped.
//!
//! A session started with `start_session` has a `reportTo`, the session waiting
//! to hear back from it. Hearing back used to be the started session's job, and
//! one that stopped on an error, ran out of quota, lost its process or simply
//! forgot left whoever waited on it waiting for ever. Droppen now says so
//! itself. Every session watching another gets one short
//! `<cross-session-message from="droppen" kind="status">` when the watched one
//!
//! * ends a turn with nothing left to run (`turn_end`);
//! * stops on an error: API error, usage or quota limit, auth, rate limit, a
//!   dead process (`error`);
//! * loses its process (`exit`);
//! * has been waiting on a permission prompt or a question for longer than
//!   `[agents] status_waiting_minutes` (`waiting`).
//!
//! The receipt travels the ordinary delivery path, so it wakes the receiver
//! exactly as a cross-session message does, and it rides the bus's hop
//! ceiling ([`super::AgentsBus::reserve_status`]): two sessions watching each
//! other stop where two messaging each other do.
//!
//! Who watches a session ([`watchers`]):
//!
//! * its `reportTo`, for every event, unless the session was started with
//!   `statusReceipts: false` or the `reportTo` turned its receipts off
//!   (`set_status_receipts`);
//! * every session that asked with `subscribe_status`, for exactly the events
//!   it named. That includes a `reportTo`: what it subscribes to replaces the
//!   default, and an empty list mutes that one session.
//!
//! One receipt per state. A turn's end is keyed by the transcript's length,
//! which every turn moves, so the same ending reported twice is sent once; a
//! pending prompt is sent once per request; an exit once per process, and not
//! at all when the failed turn just said the process died. The keys survive a
//! restart ([`AGENT_STATUS_LAST`]).
//!
//! Turn ends come from the drivers' [`Alerts::turn`] ([`alerts`] wraps the push
//! alerts and hands every call on unchanged). Exits and waits have no alert:
//! [`watch`] looks every [`POLL_INTERVAL`] at whether each watched session still
//! has a process — which every provider already answers alike, Claude Code by
//! dropping its resident and Codex and ACP by closing theirs — and at the
//! pending prompts.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use gotcha::{Json, State};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use droppen_accounts::rest::iso_ms;
use droppen_base::time::now_ms;
use droppen_http::config::AgentsSettings;
use droppen_http::error::ApiError;
use droppen_http::extract::ApiJson;
use droppen_instance::db::scope::{AGENT_STATUS, AGENT_STATUS_LAST, AGENT_STATUS_MUTED};
use droppen_instance::paths::Paths;
use droppen_provider::Alerts;
use droppen_sessions::account::LimitClass;
use droppen_sessions::attention::seen::key_of;
use droppen_sessions::{DriverStates, InjectionRunState, ResidentInfo, ScopeFilter, SessionSummary, Source};

use crate::routes::DriveState;
use crate::Drive;

use super::bus::{escape_attr, neutralize_closing_tags, ThrottleError, MAX_STATUS_HOP};
use super::routes::{bus_send_options, can_receive, is_chat, resolve_target, validate_caller};
use super::store::{self, AgentSessionMeta};
use super::token::AgentsCaller;

/// Choose which status events of another session the caller receives.
pub const AGENTS_STATUS_SUBSCRIBE_PATH: &str = "/api/agents/status/subscribe";
/// Turn the automatic receipts addressed to the caller as a `reportTo` on or off.
pub const AGENTS_STATUS_RECEIPTS_PATH: &str = "/api/agents/status/receipts";

/// How often [`watch`] looks for exits and long waits.
pub const POLL_INTERVAL: Duration = Duration::from_secs(10);
/// What a receipt says it is from: not a session, so never a ref.
pub const STATUS_SENDER: &str = "droppen";
/// How long after a failed turn reported a dead process the exit it leaves is
/// taken as the same news.
const EXIT_ECHO_WINDOW_MS: i64 = 60_000;
/// How long a turn that ended before anyone watched its session is kept for the
/// lineage that is about to land ([`adopt`]).
const UNCLAIMED_TTL: Duration = Duration::from_secs(120);
/// How many such turns are kept at most.
const UNCLAIMED_MAX: usize = 256;
/// Characters of an error or a prompt a receipt carries.
const DETAIL_CHARS: usize = 200;
/// Characters of a session title a receipt carries.
const NAME_CHARS: usize = 60;

// ------------------------------------------------------------------ events

/// One kind of status change a session can be told about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatusEvent {
    /// A turn ended and nothing is queued behind it.
    TurnEnd,
    /// A turn stopped on an error.
    Error,
    /// The session's process exited or died.
    Exit,
    /// A permission prompt or a question has been pending past the threshold.
    Waiting,
}

impl StatusEvent {
    /// Every event, the default set a `reportTo` receives.
    pub const ALL: [StatusEvent; 4] = [StatusEvent::TurnEnd, StatusEvent::Error, StatusEvent::Exit, StatusEvent::Waiting];

    /// The name the tools and the envelope use.
    pub const fn as_str(self) -> &'static str {
        match self {
            StatusEvent::TurnEnd => "turn_end",
            StatusEvent::Error => "error",
            StatusEvent::Exit => "exit",
            StatusEvent::Waiting => "waiting",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        StatusEvent::ALL.into_iter().find(|event| event.as_str() == raw.trim())
    }
}

/// What a failed turn stopped on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

    const fn label(self) -> &'static str {
        match self {
            ErrorKind::UsageLimit => "usage or quota limit",
            ErrorKind::RateLimit => "rate limit",
            ErrorKind::Auth => "authentication failed",
            ErrorKind::ApiError => "API error",
            ErrorKind::ProcessExit => "its process exited",
            ErrorKind::Interrupted => "interrupted",
            ErrorKind::Failed => "the turn failed",
        }
    }
}

/// Which [`ErrorKind`] a failed turn's text describes.
///
/// A limit is read by [`droppen_accounts::limits::classify`], the reading the
/// account rotation acts on, and wins over a death: a CLI that printed "you've
/// hit your limit" and exited stopped on the limit. Interruptions come first,
/// because a stop someone asked for is not a failure of the session's.
fn classify_error(text: &str) -> ErrorKind {
    let lower = text.to_lowercase();
    if lower.starts_with("interrupted") {
        return ErrorKind::Interrupted;
    }
    match droppen_accounts::limits::classify(text, None) {
        Some(LimitClass::Rate) => return ErrorKind::RateLimit,
        Some(LimitClass::Auth) => return ErrorKind::Auth,
        Some(_) => return ErrorKind::UsageLimit,
        None => {}
    }
    // The drivers' own words for a process that went: "claude exited with code
    // 3", "claude was sigkill", "claude died and could not be restarted",
    // "codex exited with …", "<agent> exited".
    if lower.contains("exited") || lower.contains("died") || lower.contains(" was sig") {
        return ErrorKind::ProcessExit;
    }
    if lower.contains("api error") || lower.contains("api_error") {
        return ErrorKind::ApiError;
    }
    ErrorKind::Failed
}

// ------------------------------------------------------------------ store

/// The persisted watch settings of one session: whether its own `reportTo`
/// receipts are off, and who subscribed to what.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WatchRow {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    receipts_off: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    subscribers: BTreeMap<String, BTreeSet<StatusEvent>>,
}

/// The last receipt a session's state produced.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LastReceipt {
    /// `<event>|<kind>|<transcript length>` of the last turn reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    turn: Option<String>,
    /// When it was, epoch milliseconds.
    #[serde(default)]
    turn_at: i64,
    /// The request id of the last pending prompt reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    waiting: Option<String>,
}

/// Serialises the read-modify-writes of a [`WatchRow`]: two subscriptions to
/// one session landing together must not lose one.
static ROW_WRITES: Mutex<()> = Mutex::new(());

fn read_row(paths: &Paths, subject: &str) -> WatchRow {
    store::db(paths)
        .kv_get(AGENT_STATUS, subject)
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn write_row(paths: &Paths, subject: &str, row: &WatchRow) {
    let db = store::db(paths);
    if *row == WatchRow::default() {
        db.kv_remove(AGENT_STATUS, subject);
        return;
    }
    match serde_json::to_string(row) {
        Ok(encoded) => db.kv_set(AGENT_STATUS, subject, &encoded),
        Err(error) => tracing::warn!(session = %subject, %error, "agents: cannot encode status subscriptions"),
    }
}

fn update_row(paths: &Paths, subject: &str, change: impl FnOnce(&mut WatchRow)) {
    let _held = ROW_WRITES.lock().unwrap_or_else(|e| e.into_inner());
    let mut row = read_row(paths, subject);
    change(&mut row);
    write_row(paths, subject, &row);
}

fn all_rows(paths: &Paths) -> BTreeMap<String, WatchRow> {
    store::db(paths)
        .kv_scope(AGENT_STATUS)
        .into_iter()
        .filter_map(|(key, raw)| serde_json::from_str(&raw).ok().map(|row| (key, row)))
        .collect()
}

/// Turn the automatic `reportTo` receipts of `subject` on or off.
pub fn set_receipts(paths: &Paths, subject: &str, on: bool) {
    update_row(paths, subject, |row| row.receipts_off = !on);
}

/// Set exactly which events `receiver` gets from `subject`. An empty set ends
/// the subscription, and for the `reportTo` (`keep_empty`) stays on record so
/// the default does not come back.
fn set_subscription(paths: &Paths, subject: &str, receiver: &str, events: &BTreeSet<StatusEvent>, keep_empty: bool) {
    update_row(paths, subject, |row| {
        if events.is_empty() && !keep_empty {
            row.subscribers.remove(receiver);
        } else {
            row.subscribers.insert(receiver.to_string(), events.clone());
        }
    });
}

fn set_muted(paths: &Paths, receiver: &str, muted: bool) {
    let db = store::db(paths);
    if muted {
        db.kv_set(AGENT_STATUS_MUTED, receiver, &now_ms().to_string());
    } else {
        db.kv_remove(AGENT_STATUS_MUTED, receiver);
    }
}

fn is_muted(paths: &Paths, receiver: &str) -> bool {
    store::db(paths).kv_get(AGENT_STATUS_MUTED, receiver).is_some()
}

fn read_last(paths: &Paths, subject: &str) -> LastReceipt {
    store::db(paths)
        .kv_get(AGENT_STATUS_LAST, subject)
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn write_last(paths: &Paths, subject: &str, last: &LastReceipt) {
    if let Ok(encoded) = serde_json::to_string(last) {
        store::db(paths).kv_set(AGENT_STATUS_LAST, subject, &encoded);
    }
}

// ------------------------------------------------------------------ watchers

/// One session that hears about another's status, and what about.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Watcher {
    receiver: String,
    events: BTreeSet<StatusEvent>,
}

/// Who watches `subject`, from its lineage and its watch row.
///
/// Explicit subscriptions first, each exactly as asked; then the `reportTo`,
/// for every event, unless the session's receipts are off, the `reportTo`
/// muted them, or it subscribed itself (which replaced the default). Never the
/// session itself: its own turn's end would wake it for ever.
fn watchers(subject: &str, meta: Option<&AgentSessionMeta>, row: &WatchRow, muted: &dyn Fn(&str) -> bool) -> Vec<Watcher> {
    let mut out: Vec<Watcher> = row
        .subscribers
        .iter()
        .filter(|(receiver, events)| receiver.as_str() != subject && !events.is_empty())
        .map(|(receiver, events)| Watcher {
            receiver: receiver.clone(),
            events: events.clone(),
        })
        .collect();
    if let Some(report_to) = meta.map(|m| m.report_to.trim()).filter(|r| !r.is_empty()) {
        if !row.receipts_off && report_to != subject && !row.subscribers.contains_key(report_to) && !muted(report_to) {
            out.push(Watcher {
                receiver: report_to.to_string(),
                events: StatusEvent::ALL.into_iter().collect(),
            });
        }
    }
    out
}

fn watchers_of(paths: &Paths, subject: &str) -> Vec<Watcher> {
    let meta = AgentsCaller::parse(subject).and_then(|parsed| store::get_meta(paths, parsed.source(), parsed.id()));
    watchers(subject, meta.as_ref(), &read_row(paths, subject), &|receiver| is_muted(paths, receiver))
}

/// Every watched session and who watches it.
fn watched(paths: &Paths) -> BTreeMap<String, Vec<Watcher>> {
    let meta = store::all_meta(paths);
    let rows = all_rows(paths);
    let muted: HashSet<String> = store::db(paths).kv_scope(AGENT_STATUS_MUTED).into_keys().collect();
    let none = WatchRow::default();
    let subjects: BTreeSet<&String> = meta.keys().chain(rows.keys()).collect();
    subjects
        .into_iter()
        .filter_map(|subject| {
            let found = watchers(subject, meta.get(subject), rows.get(subject).unwrap_or(&none), &|r| muted.contains(r));
            (!found.is_empty()).then(|| (subject.clone(), found))
        })
        .collect()
}

// ------------------------------------------------------------------ engine

/// What the receipts remember between events, one per [`Drive`].
pub struct StatusReceipts {
    tracker: Mutex<Tracker>,
    waiting_after: Mutex<Option<Duration>>,
}

impl Default for StatusReceipts {
    fn default() -> Self {
        Self {
            tracker: Mutex::new(Tracker::default()),
            waiting_after: Mutex::new(AgentsSettings::default().status_waiting_after()),
        }
    }
}

#[derive(Default)]
struct Tracker {
    /// Watched sessions that had a process at the last look.
    alive: HashSet<String>,
    /// Turns that ended before anybody watched their session, by session: a
    /// spawned session's first turn can end before `start_session` has written
    /// its lineage down ([`adopt`]).
    unclaimed: HashMap<String, (Instant, TurnEnded)>,
}

impl Tracker {
    fn stash(&mut self, subject: String, ended: TurnEnded, now: Instant) {
        self.unclaimed.retain(|_, (at, _)| now.saturating_duration_since(*at) < UNCLAIMED_TTL);
        if self.unclaimed.len() >= UNCLAIMED_MAX {
            if let Some(oldest) = self.unclaimed.iter().min_by_key(|(_, (at, _))| *at).map(|(key, _)| key.clone()) {
                self.unclaimed.remove(&oldest);
            }
        }
        self.unclaimed.insert(subject, (now, ended));
    }
}

/// How a turn ended, as the driver said.
#[derive(Debug, Clone)]
struct TurnEnded {
    outcome: InjectionRunState,
    error: Option<String>,
    /// The session's resident in the driver's snapshot taken as the turn closed.
    resident: Option<ResidentInfo>,
}

impl StatusReceipts {
    /// Apply `[agents] status_waiting_minutes`.
    pub fn configure(&self, settings: &AgentsSettings) {
        self.set_waiting_after(settings.status_waiting_after());
    }

    /// How long a prompt waits before a `waiting` receipt; `None` turns them off.
    pub fn set_waiting_after(&self, after: Option<Duration>) {
        *self.waiting_after.lock().unwrap_or_else(|e| e.into_inner()) = after;
    }

    fn waiting_after(&self) -> Option<Duration> {
        *self.waiting_after.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn tracker(&self) -> std::sync::MutexGuard<'_, Tracker> {
        self.tracker.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// A session's turn ended: tell whoever watches it.
pub async fn turn_ended(drive: &Drive, source: Source, id: &str, outcome: InjectionRunState, error: Option<String>, resident: Option<ResidentInfo>) {
    if outcome == InjectionRunState::Running {
        return;
    }
    let subject = key_of(source, id);
    let ended = TurnEnded { outcome, error, resident };
    let found = {
        // The look and the stash under one hold, against `adopt`'s: a turn is
        // either seen with its lineage or kept until the lineage lands.
        let mut tracker = drive.agent_status.tracker();
        let found = watchers_of(&drive.paths, &subject);
        if found.is_empty() {
            tracker.stash(subject, ended, Instant::now());
            return;
        }
        if drive.providers.has_resident(source, id) {
            tracker.alive.insert(subject.clone());
        }
        found
    };
    report_turn(drive, source, id, &subject, &found, &ended).await;
}

/// `start_session` wrote the lineage of `(source, id)`: report a turn of its
/// that ended before it did.
pub(super) async fn adopt(drive: &Drive, source: Source, id: &str) {
    let subject = key_of(source, id);
    let (found, ended) = {
        let mut tracker = drive.agent_status.tracker();
        let Some((_, ended)) = tracker.unclaimed.remove(&subject) else {
            return;
        };
        let found = watchers_of(&drive.paths, &subject);
        if found.is_empty() {
            return;
        }
        if drive.providers.has_resident(source, id) {
            tracker.alive.insert(subject.clone());
        }
        (found, ended)
    };
    report_turn(drive, source, id, &subject, &found, &ended).await;
}

async fn report_turn(drive: &Drive, source: Source, id: &str, subject: &str, found: &[Watcher], ended: &TurnEnded) {
    let queued = ended.resident.as_ref().is_some_and(|r| r.queued > 0);
    let (event, kind) = match ended.outcome {
        InjectionRunState::Running => return,
        // Not idle: the turn queued behind this one is about to start, and its
        // end is the one to report.
        InjectionRunState::Ok if queued => return,
        InjectionRunState::Ok => (StatusEvent::TurnEnd, None),
        InjectionRunState::Failed => {
            let kind = classify_error(ended.error.as_deref().unwrap_or_default());
            // A stop that hands the session straight to the message queued
            // behind it — `send_message`'s `interrupt` — is no stop.
            if kind == ErrorKind::Interrupted && queued {
                return;
            }
            (StatusEvent::Error, Some(kind))
        }
    };
    let facts = Facts::read(drive, source, id).await;
    let now = now_ms();
    let length = facts
        .length
        .map(|n| n.to_string())
        .or_else(|| drive.providers.injection_for(source, id).and_then(|injection| injection.finished_at.0));
    let key = format!(
        "{}|{}|{}",
        event.as_str(),
        kind.map(ErrorKind::as_str).unwrap_or("-"),
        length.unwrap_or_else(|| format!("@{now}"))
    );
    {
        let _held = drive.agent_status.tracker();
        let mut last = read_last(&drive.paths, subject);
        if last.turn.as_deref() == Some(key.as_str()) {
            tracing::debug!(session = %subject, %key, "agents: status unchanged; no receipt");
            return;
        }
        last.turn = Some(key);
        last.turn_at = now;
        write_last(&drive.paths, subject, &last);
    }
    let headline = match kind {
        None => "finished its turn and is idle".to_string(),
        Some(kind) => format!("stopped on an error ({})", kind.label()),
    };
    let note = ended
        .resident
        .as_ref()
        .filter(|r| r.background > 0)
        .map(|r| counted(r.background, "background task", "still running"));
    let notice = Notice {
        event,
        subject: subject.to_string(),
        name: facts.name,
        status: if kind.is_some() { "error" } else { "idle" },
        error_kind: kind,
        headline,
        detail: ended.error.as_deref().filter(|_| kind.is_some()).map(|text| one_line(text, DETAIL_CHARS)),
        detail_label: "error",
        last: facts.last,
        note,
        since_ms: now,
        now,
    };
    deliver_all(drive, found, &notice).await;
}

/// Look once at every watched session: who lost its process, and who has been
/// waiting on a prompt past the threshold. [`watch`] calls it every
/// [`POLL_INTERVAL`]; `now` is epoch milliseconds.
pub async fn tick(drive: &Drive, now: i64) {
    let watching = watched(&drive.paths);
    let alive_now: Vec<(String, bool)> = watching
        .keys()
        .filter_map(|subject| {
            let parsed = AgentsCaller::parse(subject)?;
            Some((subject.clone(), drive.providers.has_resident(parsed.source(), parsed.id())))
        })
        .collect();
    let exited: Vec<String> = {
        let mut tracker = drive.agent_status.tracker();
        tracker.alive.retain(|subject| watching.contains_key(subject));
        alive_now
            .into_iter()
            .filter_map(|(subject, alive)| {
                if alive {
                    tracker.alive.insert(subject);
                    None
                } else {
                    tracker.alive.remove(&subject).then_some(subject)
                }
            })
            .collect()
    };
    for subject in exited {
        report_exit(drive, &subject, &watching[&subject], now).await;
    }
    if let Some(after) = drive.agent_status.waiting_after() {
        report_waits(drive, &watching, after, now).await;
    }
}

async fn report_exit(drive: &Drive, subject: &str, found: &[Watcher], now: i64) {
    let Some(parsed) = AgentsCaller::parse(subject) else { return };
    {
        let _held = drive.agent_status.tracker();
        let last = read_last(&drive.paths, subject);
        let reported_death = last.turn.as_deref().is_some_and(|key| key.starts_with("error|process_exit|"));
        if reported_death && now.saturating_sub(last.turn_at) < EXIT_ECHO_WINDOW_MS {
            tracing::debug!(session = %subject, "agents: the failed turn already reported this exit");
            return;
        }
    }
    if !found.iter().any(|w| w.events.contains(&StatusEvent::Exit)) {
        return;
    }
    let archived = drive.transcripts.is_archived(&drive.paths, parsed.source(), parsed.id()).await;
    let facts = Facts::read(drive, parsed.source(), parsed.id()).await;
    let notice = Notice {
        event: StatusEvent::Exit,
        subject: subject.to_string(),
        name: facts.name,
        status: "exited",
        error_kind: None,
        headline: if archived {
            "was archived and its process is gone".to_string()
        } else {
            "has no running process any more; the next message starts it again".to_string()
        },
        detail: None,
        detail_label: "",
        last: facts.last,
        note: None,
        since_ms: now,
        now,
    };
    deliver_all(drive, found, &notice).await;
}

/// The oldest prompt a session is waiting on.
struct Pending {
    request_id: String,
    created_ms: i64,
    question: bool,
    what: String,
}

fn keep_oldest(map: &mut HashMap<String, Pending>, session: String, pending: Pending) {
    match map.get(&session) {
        Some(held) if held.created_ms <= pending.created_ms => {}
        _ => {
            map.insert(session, pending);
        }
    }
}

async fn report_waits(drive: &Drive, watching: &BTreeMap<String, Vec<Watcher>>, after: Duration, now: i64) {
    let after_ms = i64::try_from(after.as_millis()).unwrap_or(i64::MAX);
    let mut permissions: HashMap<String, Pending> = HashMap::new();
    for prompt in drive.injections.host.permissions().all_pending() {
        let pending = Pending {
            request_id: prompt.request_id,
            created_ms: prompt.created_ms,
            question: false,
            what: prompt.title,
        };
        keep_oldest(&mut permissions, prompt.session_id, pending);
    }
    let mut questions: HashMap<String, Pending> = HashMap::new();
    for asked in drive.injections.host.questions().all_pending() {
        let what = asked
            .questions
            .as_array()
            .and_then(|list| list.first())
            .and_then(|first| first.get("question"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("a question")
            .to_string();
        let pending = Pending {
            request_id: asked.request_id,
            created_ms: asked.created_ms,
            question: true,
            what,
        };
        keep_oldest(&mut questions, asked.session_id, pending);
    }
    if permissions.is_empty() && questions.is_empty() {
        return;
    }
    for (subject, found) in watching {
        let Some(parsed) = AgentsCaller::parse(subject) else { continue };
        let caps = drive.providers.capabilities(parsed.source());
        let candidates = [
            caps.permissions.then(|| permissions.get(parsed.id())).flatten(),
            caps.questions.then(|| questions.get(parsed.id())).flatten(),
        ];
        let Some(pending) = candidates.into_iter().flatten().min_by_key(|p| p.created_ms) else {
            continue;
        };
        if now.saturating_sub(pending.created_ms) < after_ms {
            continue;
        }
        {
            let _held = drive.agent_status.tracker();
            let mut last = read_last(&drive.paths, subject);
            if last.waiting.as_deref() == Some(pending.request_id.as_str()) {
                continue;
            }
            last.waiting = Some(pending.request_id.clone());
            write_last(&drive.paths, subject, &last);
        }
        if !found.iter().any(|w| w.events.contains(&StatusEvent::Waiting)) {
            continue;
        }
        let facts = Facts::read(drive, parsed.source(), parsed.id()).await;
        let on = if pending.question { "a question" } else { "a permission prompt" };
        let notice = Notice {
            event: StatusEvent::Waiting,
            subject: subject.clone(),
            name: facts.name,
            status: if pending.question { "waiting_question" } else { "waiting_permission" },
            error_kind: None,
            headline: format!("has been waiting on {on} for {}", duration_label(now.saturating_sub(pending.created_ms))),
            detail: Some(one_line(&pending.what, DETAIL_CHARS)),
            detail_label: "asking",
            last: facts.last,
            note: Some(format!("request id: {}", pending.request_id)),
            since_ms: pending.created_ms,
            now,
        };
        deliver_all(drive, found, &notice).await;
    }
}

// ------------------------------------------------------------------ the receipt

/// What a receipt says about its session.
struct Facts {
    /// `@agentName`, else the title.
    name: Option<String>,
    /// The last thing it said, as one clipped line.
    last: Option<String>,
    /// Its transcript's length, which every turn moves.
    length: Option<u64>,
}

impl Facts {
    async fn read(drive: &Drive, source: Source, id: &str) -> Facts {
        let summary = drive.transcripts.find_summary(&drive.paths, source, id).await;
        let meta = store::get_meta(&drive.paths, source, id);
        let last = match &summary {
            Some(summary) => drive
                .transcripts
                .read_echo(source, Path::new(&summary.file_path))
                .await
                .map(|echo| echo.snippet()),
            None => None,
        };
        Facts {
            name: display_name(summary.as_ref(), meta.as_ref()),
            last,
            length: summary.map(|s| s.size_bytes),
        }
    }
}

fn display_name(summary: Option<&SessionSummary>, meta: Option<&AgentSessionMeta>) -> Option<String> {
    let agent = summary
        .and_then(|s| s.agent_name.clone())
        .or_else(|| meta.and_then(|m| m.agent_name.clone()))
        .filter(|name| !name.trim().is_empty());
    if let Some(agent) = agent {
        return Some(format!("@{}", agent.trim()));
    }
    summary
        .map(|s| s.title.trim())
        .filter(|title| !title.is_empty())
        .map(|title| one_line(title, NAME_CHARS))
}

/// One receipt, before it is addressed.
struct Notice {
    event: StatusEvent,
    subject: String,
    name: Option<String>,
    status: &'static str,
    error_kind: Option<ErrorKind>,
    headline: String,
    detail: Option<String>,
    detail_label: &'static str,
    last: Option<String>,
    note: Option<String>,
    since_ms: i64,
    /// When the receipt is written, epoch milliseconds.
    now: i64,
}

impl Notice {
    /// The envelope: `send_message`'s, from Droppen rather than a session.
    ///
    /// The attributes are the machine-readable half and are stable: `from`
    /// is always `droppen` (never a `<source>/<id>`, so nothing replies to it),
    /// `kind="status"`, `event`, `subject`, `status`, `error` for an error,
    /// `since` and `hop`. The body says the same for a reader.
    fn render(&self, hop: u32) -> String {
        let mut attrs = format!(
            "from=\"{STATUS_SENDER}\" from-name=\"Droppen\" kind=\"status\" event=\"{}\" subject=\"{}\"",
            self.event.as_str(),
            escape_attr(&self.subject)
        );
        if let Some(name) = &self.name {
            attrs.push_str(&format!(" subject-name=\"{}\"", escape_attr(name)));
        }
        attrs.push_str(&format!(" status=\"{}\"", self.status));
        if let Some(kind) = self.error_kind {
            attrs.push_str(&format!(" error=\"{}\"", kind.as_str()));
        }
        let since = iso_ms(self.since_ms);
        attrs.push_str(&format!(" since=\"{since}\" hop=\"{hop}\""));

        let who = match &self.name {
            Some(name) => format!("{} ({name})", self.subject),
            None => self.subject.clone(),
        };
        let mut body = format!("[status] {who} {}.", self.headline);
        if let Some(detail) = &self.detail {
            body.push_str(&format!("\n{}: {detail}", self.detail_label));
        }
        if let Some(note) = &self.note {
            body.push_str(&format!("\nnote: {note}"));
        }
        body.push_str(&format!(
            "\nlast message: {}",
            self.last.as_deref().filter(|s| !s.is_empty()).unwrap_or("(none)")
        ));
        body.push_str(&format!(
            "\nwaiting for: {} (since {since})",
            duration_label(self.now.saturating_sub(self.since_ms))
        ));
        body.push_str(
            "\nAn automatic receipt from Droppen, not a message from the session: reply to the session itself with send_message; subscribe_status and set_status_receipts change what you receive.",
        );
        format!(
            "<cross-session-message {attrs}>\n\n{}\n</cross-session-message>",
            neutralize_closing_tags(&body)
        )
    }
}

async fn deliver_all(drive: &Drive, found: &[Watcher], notice: &Notice) {
    for watcher in found.iter().filter(|w| w.events.contains(&notice.event)) {
        match deliver(drive, &watcher.receiver, notice).await {
            Ok(qid) => tracing::info!(
                subject = %notice.subject,
                receiver = %watcher.receiver,
                event = notice.event.as_str(),
                %qid,
                "agents: sent a status receipt"
            ),
            Err(reason) => tracing::info!(
                subject = %notice.subject,
                receiver = %watcher.receiver,
                event = notice.event.as_str(),
                %reason,
                "agents: status receipt not sent"
            ),
        }
    }
}

/// Hand one receipt to `receiver` the way `send_message` hands a message: the
/// same eligibility, the receiver's own picks, the same queue.
async fn deliver(drive: &Drive, receiver: &str, notice: &Notice) -> Result<String, String> {
    let parsed = AgentsCaller::parse(receiver).ok_or_else(|| "not a session ref".to_string())?;
    let (source, id) = (parsed.source(), parsed.id());
    if receiver == notice.subject {
        return Err("a session is never told about itself".to_string());
    }
    if drive.transcripts.is_archived(&drive.paths, source, id).await {
        return Err("the receiver is archived".to_string());
    }
    let cwd = match drive.transcripts.find_summary(&drive.paths, source, id).await {
        Some(summary) => {
            if !can_receive(drive, &summary) {
                return Err("the receiver cannot take cross-session messages".to_string());
            }
            let (can_send, reason) = drive.transcripts.sendability(
                summary.source,
                summary.scope,
                summary.status,
                drive.providers.is_running(source, id),
                drive.providers.has_resident(source, id),
            );
            if !can_send {
                return Err(reason.unwrap_or_else(|| "the receiver cannot accept input right now".to_string()));
            }
            summary.cwd.0
        }
        None if drive.providers.has_resident(source, id) => store::get_meta(&drive.paths, source, id).and_then(|m| m.cwd),
        None => return Err("the receiver session was not found".to_string()),
    };
    let reservation = drive
        .agents
        .reserve_status(&notice.subject, receiver, Instant::now())
        .map_err(|error| match error {
            ThrottleError::HopLimitExceeded => format!("hop limit ({MAX_STATUS_HOP}) reached"),
            _ => "rate limited".to_string(),
        })?;
    let text = notice.render(reservation.hop());
    let qid = uuid::Uuid::new_v4().to_string();
    let mut options = bus_send_options(drive, source, id);
    options.message_id = Some(qid.clone());
    match drive.providers.send_to_session(source, id, cwd.as_deref(), &text, &options).await {
        Ok(_) => reservation.commit(),
        Err(error) => {
            reservation.rollback();
            return Err(error.client_message("delivery failed"));
        }
    }
    store::record_audit(
        &drive.paths,
        STATUS_SENDER,
        "status_receipt",
        Some(receiver),
        Some(&qid),
        &format!("{} receipt about {}", notice.event.as_str(), notice.subject),
        None,
        &text,
    );
    Ok(qid)
}

/// `text` as one line of at most `max` characters.
fn one_line(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = flat.chars();
    let head: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn duration_label(ms: i64) -> String {
    let minutes = ms.max(0) / 60_000;
    match minutes {
        0 => "under a minute".to_string(),
        1..=59 => format!("{minutes}m"),
        _ => format!("{}h{:02}m", minutes / 60, minutes % 60),
    }
}

fn counted(n: u32, what: &str, tail: &str) -> String {
    if n == 1 {
        format!("1 {what} {tail}")
    } else {
        format!("{n} {what}s {tail}")
    }
}

// ------------------------------------------------------------------ wiring

/// The drivers' alerts with status receipts beside them: every alert reaches
/// `inner` exactly as it came, and then a turn's end is read for the sessions
/// that watch it, on a task of its own so the driver is not held up.
pub fn alerts(inner: Arc<dyn Alerts>, drive: &Arc<Drive>) -> Arc<dyn Alerts> {
    Arc::new(StatusAlerts {
        inner,
        drive: Arc::downgrade(drive),
    })
}

struct StatusAlerts {
    inner: Arc<dyn Alerts>,
    drive: Weak<Drive>,
}

impl Alerts for StatusAlerts {
    fn turn(&self, paths: Arc<Paths>, source: Source, id: String, outcome: InjectionRunState, error: Option<String>, driver: DriverStates) {
        let resident = driver.resident(source, &id);
        let ours = (outcome != InjectionRunState::Running).then(|| (id.clone(), error.clone()));
        self.inner.turn(paths, source, id, outcome, error, driver);
        let Some((id, error)) = ours else { return };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        let drive = self.drive.clone();
        runtime.spawn(async move {
            if let Some(drive) = drive.upgrade() {
                turn_ended(&drive, source, &id, outcome, error, resident).await;
            }
        });
    }

    fn question(&self, paths: Arc<Paths>, source: Source, id: String, question: String) {
        self.inner.question(paths, source, id, question);
    }

    fn rotation(
        &self,
        paths: Arc<Paths>,
        source: Source,
        id: String,
        outcome: droppen_sessions::account::RotationOutcome,
        trigger: droppen_sessions::account::RotationTrigger,
        text: String,
    ) {
        self.inner.rotation(paths, source, id, outcome, trigger, text);
    }
}

/// Look for exits and long waits every [`POLL_INTERVAL`]
/// (`DROPPEN_AGENT_STATUS_POLL_MS`) until `cancel`, or until the drive is gone.
pub fn watch(drive: &Arc<Drive>, cancel: CancellationToken) {
    let drive = Arc::downgrade(drive);
    let every = droppen_provider::env_ms("DROPPEN_AGENT_STATUS_POLL_MS", POLL_INTERVAL);
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(every);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // The first tick is immediate; the first look waits a whole interval.
        ticker.tick().await;
        loop {
            tokio::select! {
                () = cancel.cancelled() => break,
                _ = ticker.tick() => {
                    let Some(drive) = drive.upgrade() else { break };
                    tick(&drive, now_ms()).await;
                }
            }
        }
    });
}

// ------------------------------------------------------------------ routes

/// Request body of `POST /api/agents/status/subscribe`.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscribeStatusBody {
    /// Session to watch: `<source>/<id>` or a unique `agentName` / `@agentName`.
    pub target: String,
    /// Exactly the events to receive (`turn_end`, `error`, `exit`, `waiting`);
    /// empty unsubscribes.
    pub events: Vec<String>,
}

/// Response of `POST /api/agents/status/subscribe`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscribeStatusResponse {
    /// Canonical ref of the watched session.
    pub target: String,
    /// The events the caller receives from it from now on.
    pub events: Vec<StatusEvent>,
    /// Whether the caller is the target's `reportTo`, whose default this replaced.
    pub report_to: bool,
}

/// Request body of `POST /api/agents/status/receipts`.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusReceiptsBody {
    /// Whether sessions that report to the caller send it automatic receipts.
    pub enabled: bool,
}

/// Response of `POST /api/agents/status/receipts`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusReceiptsResponse {
    /// The setting now in force.
    pub enabled: bool,
}

fn parse_events(raw: &[String]) -> Result<BTreeSet<StatusEvent>, ApiError> {
    raw.iter()
        .map(|name| {
            StatusEvent::parse(name)
                .ok_or_else(|| ApiError::bad_request(format!("unknown status event '{name}'; expected turn_end, error, exit or waiting")))
        })
        .collect()
}

/// `POST /api/agents/status/subscribe` — receive exactly the named status
/// events of a session the caller could `read_session`.
pub async fn subscribe_agent_status(
    State(state): State<DriveState>,
    caller: AgentsCaller,
    ApiJson(body): ApiJson<SubscribeStatusBody>,
) -> Result<Json<SubscribeStatusResponse>, ApiError> {
    let drive = &state.drive;
    let events = parse_events(&body.events)?;
    let bindings = drive.accounts.session_account_map().await;
    let drivers = drive.providers.driver_states();
    // `read_session`'s reach, exactly: owned and external non-chat sessions.
    let sessions = drive
        .transcripts
        .list_and_filter(&drive.paths, &bindings, &drivers, None, None, ScopeFilter::All)
        .await;
    validate_caller(drive, &caller, Some(&sessions)).await?;

    let eligible: Vec<&SessionSummary> = sessions.iter().filter(|s| !is_chat(&drive.paths, s)).collect();
    let all_meta = store::all_meta(&drive.paths);
    let resolved = resolve_target(drive, &body.target, &eligible, &all_meta).await?;
    let target = resolved.key();
    let caller_ref = caller.key();
    if target == caller_ref {
        return Err(ApiError::bad_request("cannot subscribe to your own status"));
    }
    let report_to = all_meta.get(&target).is_some_and(|meta| meta.report_to.trim() == caller_ref);
    set_subscription(&drive.paths, &target, &caller_ref, &events, report_to);

    let names: Vec<&str> = events.iter().map(|event| event.as_str()).collect();
    store::record_audit(
        &drive.paths,
        &caller_ref,
        "subscribe_status",
        Some(&target),
        None,
        &format!("status events: [{}]", names.join(", ")),
        None,
        &names.join(","),
    );
    Ok(Json(SubscribeStatusResponse {
        target,
        events: events.into_iter().collect(),
        report_to,
    }))
}

/// `POST /api/agents/status/receipts` — the caller's "don't notify me": turn
/// off (or back on) the automatic receipts sent to it as a `reportTo`.
/// Subscriptions it made itself are not touched.
pub async fn set_agent_status_receipts(
    State(state): State<DriveState>,
    caller: AgentsCaller,
    ApiJson(body): ApiJson<StatusReceiptsBody>,
) -> Result<Json<StatusReceiptsResponse>, ApiError> {
    let drive = &state.drive;
    validate_caller(drive, &caller, None).await?;
    let caller_ref = caller.key();
    set_muted(&drive.paths, &caller_ref, !body.enabled);
    store::record_audit(
        &drive.paths,
        &caller_ref,
        "set_status_receipts",
        Some(&caller_ref),
        None,
        &format!("reportTo receipts enabled={}", body.enabled),
        None,
        if body.enabled { "on" } else { "off" },
    );
    Ok(Json(StatusReceiptsResponse { enabled: body.enabled }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lineage as `start_session` writes it, read back the way the store does.
    fn meta(report_to: &str) -> AgentSessionMeta {
        serde_json::from_value(serde_json::json!({
            "createdBy": report_to,
            "reportTo": report_to,
            "createdAt": "2026-11-29T00:00:00.000Z",
        }))
        .expect("lineage")
    }

    #[test]
    fn errors_are_classified_limits_first_then_deaths() {
        for (text, kind) in [
            ("interrupted from Droppen", ErrorKind::Interrupted),
            ("You've hit your session limit · resets 2:30am (Asia/Tokyo)", ErrorKind::UsageLimit),
            ("You've hit your weekly limit · resets Sep 20 at 7am", ErrorKind::UsageLimit),
            ("Credit balance is too low", ErrorKind::UsageLimit),
            ("API Error: 429 Too Many Requests", ErrorKind::RateLimit),
            ("Invalid API key · Please run /login", ErrorKind::Auth),
            ("claude exited with code 3\nYou've hit your session limit", ErrorKind::UsageLimit),
            (
                "claude exited with code 3\nthe session was recovered; this turn was not",
                ErrorKind::ProcessExit,
            ),
            ("claude was sigkill", ErrorKind::ProcessExit),
            ("claude died and could not be restarted: no binary", ErrorKind::ProcessExit),
            ("API Error: 500 internal server error", ErrorKind::ApiError),
            ("something else went wrong", ErrorKind::Failed),
        ] {
            assert_eq!(classify_error(text), kind, "{text}");
        }
    }

    #[test]
    fn a_report_to_hears_everything_unless_muted_replaced_or_turned_off() {
        let lineage = meta("claude/boss");
        let never = |_: &str| false;
        let all: BTreeSet<StatusEvent> = StatusEvent::ALL.into_iter().collect();

        let default = watchers("claude/w", Some(&lineage), &WatchRow::default(), &never);
        assert_eq!(
            default,
            vec![Watcher {
                receiver: "claude/boss".into(),
                events: all.clone()
            }]
        );

        assert!(
            watchers("claude/w", Some(&lineage), &WatchRow::default(), &|r| r == "claude/boss").is_empty(),
            "muted"
        );
        let off = WatchRow {
            receipts_off: true,
            ..WatchRow::default()
        };
        assert!(
            watchers("claude/w", Some(&lineage), &off, &never).is_empty(),
            "turned off for the session"
        );
        assert!(
            watchers("claude/w", None, &WatchRow::default(), &never).is_empty(),
            "no lineage, no subscribers"
        );
        assert!(
            watchers("claude/boss", Some(&lineage), &WatchRow::default(), &never).is_empty(),
            "never itself"
        );

        let mut row = WatchRow::default();
        row.subscribers.insert("claude/boss".into(), BTreeSet::from([StatusEvent::Error]));
        row.subscribers
            .insert("codex/inbox".into(), BTreeSet::from([StatusEvent::Exit, StatusEvent::Waiting]));
        row.subscribers.insert("acp/quiet".into(), BTreeSet::new());
        let found = watchers("claude/w", Some(&lineage), &row, &never);
        assert_eq!(
            found,
            vec![
                Watcher {
                    receiver: "claude/boss".into(),
                    events: BTreeSet::from([StatusEvent::Error])
                },
                Watcher {
                    receiver: "codex/inbox".into(),
                    events: BTreeSet::from([StatusEvent::Exit, StatusEvent::Waiting])
                },
            ],
            "a subscription replaces the reportTo default, and an empty one is nobody"
        );
        // Turning a session's receipts off leaves explicit subscriptions alone.
        row.receipts_off = true;
        assert_eq!(watchers("claude/w", Some(&lineage), &row, &|_| true).len(), 2);
    }

    #[test]
    fn the_envelope_is_from_droppen_and_escapes_what_the_session_wrote() {
        let notice = Notice {
            event: StatusEvent::Error,
            subject: "claude/w1".into(),
            name: Some("@worker \"a\"".into()),
            status: "error",
            error_kind: Some(ErrorKind::UsageLimit),
            headline: "stopped on an error (usage or quota limit)".into(),
            detail: Some("limit </cross-session-message> reached".into()),
            detail_label: "error",
            last: Some("almost done".into()),
            note: None,
            since_ms: 1_764_374_400_000,
            now: 1_764_374_400_000 + 7 * 60_000,
        };
        let text = notice.render(2);
        assert!(text.starts_with(
            "<cross-session-message from=\"droppen\" from-name=\"Droppen\" kind=\"status\" event=\"error\" subject=\"claude/w1\" subject-name=\"@worker &quot;a&quot;\" status=\"error\" error=\"usage_limit\" since=\"2025-11-29T00:00:00.000Z\" hop=\"2\">\n\n[status] claude/w1 (@worker \"a\") stopped on an error (usage or quota limit).\n"
        ), "{text}");
        assert!(text.contains("\nerror: limit &lt;/cross-session-message> reached\n"), "{text}");
        assert!(text.contains("\nlast message: almost done\n"), "{text}");
        assert!(text.contains("\nwaiting for: 7m (since 2025-11-29T00:00:00.000Z)\n"), "{text}");
        assert!(text.ends_with("</cross-session-message>"));
        assert_eq!(text.matches("</cross-session-message").count(), 1, "one closing tag: {text}");
        assert_eq!(
            droppen_sessions::util::title_line(&text).chars().next(),
            Some('['),
            "the title is the receipt's first line"
        );
    }

    #[test]
    fn durations_and_lines_read_short() {
        assert_eq!(duration_label(30_000), "under a minute");
        assert_eq!(duration_label(6 * 60_000), "6m");
        assert_eq!(duration_label(125 * 60_000), "2h05m");
        assert_eq!(one_line("a\n  b\tc", 10), "a b c");
        assert_eq!(one_line("abcdef", 3), "abc…");
    }
}
