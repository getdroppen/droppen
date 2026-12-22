//! A schedule as the routes serve it and the store keeps it.
//!
//! Two shapes, on purpose. [`Schedule`] and [`ScheduleRun`] are the wire: what
//! the routes answer with and what the generated client types. [`Body`] is the
//! `payload` column: the same definition plus what only the store needs, kept
//! as JSON that a newer binary may have added keys to. Everything here that a
//! later release may extend (the trigger, the action) is held in the body as a
//! [`Value`] and decoded on the way out, so a schedule this binary does not
//! understand is kept, left alone and never fired, rather than lost.
//! [`super::compat`] says what counts as not understood, and what a later
//! release that adds to these shapes has to do.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use gotcha::Schematic;

use droppen_http::extract::ONE_FIELD;
use droppen_http::openapi_ext::{Nullable, Optional};
use droppen_sessions::Source;

use super::compat;

/* ── the wire ────────────────────────────────────────────────────────── */

/// Where a schedule is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleStatus {
    /// It fires when its time comes.
    Active,
    /// Switched off; it keeps its definition and its runs, and has no next run.
    Paused,
    /// Done: a one-shot that has been through its moment, or a recurring
    /// schedule that reached its `maxRuns`.
    Completed,
    /// A recurring schedule whose `expiresAt` went by.
    Expired,
    /// A session asked for it to run with a permission that is dangerous, or
    /// not known to be safe, and no person has approved that yet. It does not
    /// run, not by hand either.
    NeedsApproval,
}

impl ScheduleStatus {
    /// The column value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Completed => "completed",
            Self::Expired => "expired",
            Self::NeedsApproval => "needs_approval",
        }
    }

    /// A column value this binary knows, or `None` for one a newer one wrote.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "active" => Some(Self::Active),
            "paused" => Some(Self::Paused),
            "completed" => Some(Self::Completed),
            "expired" => Some(Self::Expired),
            "needs_approval" => Some(Self::NeedsApproval),
            _ => None,
        }
    }

    /// Completed or expired: it will not fire again unless someone changes it,
    /// and it does not count against the instance's limit.
    pub fn is_finished(self) -> bool {
        matches!(self, Self::Completed | Self::Expired)
    }
}

/// When a schedule fires: a recurring expression, or one moment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub enum ScheduleTrigger {
    /// A five-field cron expression, read in the server's local time zone.
    Cron(String),
    /// One moment, RFC 3339 with an offset, so no zone rules are needed.
    At(String),
}

impl ScheduleTrigger {
    /// Whether `key` names a kind of trigger this binary has.
    pub(crate) fn has_key(key: &str) -> bool {
        matches!(key, "cron" | "at")
    }

    /// The trigger `key` and `value` make, if this binary knows it.
    pub(crate) fn of_key(key: &str, value: &Value) -> Option<Self> {
        serde_json::from_value(Value::Object(Map::from_iter([(key.to_string(), value.clone())]))).ok()
    }
}

/// What a recurring schedule does when the session its previous run started is
/// still working. One that sends a message has `ifBusy` for that, and is always
/// `skip` here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleOverlap {
    /// Skip this run and record why.
    Skip,
    /// Start another session beside it.
    Allow,
}

/// What a schedule does about a time that went by while nothing could run it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleMissed {
    /// Record the miss and wait for the next time.
    Skip,
    /// Run once when the server is back, if it is back within a day, saying
    /// how late the run is.
    RunOnce,
}

/// What a schedule does when it fires.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScheduleAction {
    /// Start a new session with a prompt.
    StartSession(StartSessionAction),
    /// Send a message to a session that is there.
    SendMessage(SendMessageAction),
}

impl ScheduleAction {
    /// The `action_kind` column.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::StartSession(_) => "start_session",
            Self::SendMessage(_) => "send_message",
        }
    }

    /// An action of the kind and, for a start, on the source `action` names
    /// with nothing asked of it, which is what a stored one is read against,
    /// key by key; or which of the two this binary does not know.
    pub(crate) fn blank(action: &Map<String, Value>) -> Result<Self, &'static str> {
        let word = |key: &str| action.get(key).and_then(Value::as_str);
        match word("kind") {
            Some("start_session") => {
                let source = word("source").and_then(Source::parse).ok_or("source")?;
                Ok(Self::StartSession(StartSessionAction::new(source, String::new(), String::new())))
            }
            Some("send_message") => Ok(Self::SendMessage(SendMessageAction::new(String::new(), String::new()))),
            _ => Err("kind"),
        }
    }

    /// Whether `key` is one an action of this kind has.
    pub(crate) fn has_key(&self, key: &str) -> bool {
        match self {
            Self::StartSession(_) => key == "kind" || StartSessionAction::KEYS.contains(&key),
            Self::SendMessage(_) => key == "kind" || SendMessageAction::KEYS.contains(&key),
        }
    }
}

/// Start a new session in `cwd` on `source` with `prompt`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct StartSessionAction {
    /// Which CLI the session runs on.
    pub source: Source,
    /// Working directory, resolved and checked to be a directory when stored.
    pub cwd: String,
    /// The first message.
    pub prompt: String,
    /// `--model`, or `null` (see `legacyStart` for what an unset one means).
    #[serde(default)]
    pub model: Nullable<String>,
    /// Reasoning effort, or `null`.
    #[serde(default)]
    pub effort: Nullable<String>,
    /// Permission / sandbox mode, or `null`.
    #[serde(default)]
    pub permission: Nullable<String>,
    /// The configured ACP agent the session runs on: required for `acp`,
    /// refused for any other source.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub acp_agent: Optional<String>,
    /// The login it runs under: a stored account's id or name, or `"local"`
    /// for the CLI's own. Absent, the account a new session starts on.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub account: Optional<String>,
    /// The session's title. `{date}` and `{time}` become the run's local date
    /// (`YYYY-MM-DD`) and time (`HH:MM`).
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub title: Optional<String>,
    /// The session the started one reports to, as `start_session`'s
    /// `reportTo`. Absent, it reports to none.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub report_to: Optional<String>,
    /// Whether `reportTo` gets the started session's automatic status
    /// receipts; `true` when absent.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub status_receipts: Optional<bool>,
    /// What becomes of the started session once its first turn is over;
    /// `keep` when absent.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub after_run: Optional<ScheduleAfterRun>,
}

impl StartSessionAction {
    /// The keys it has in JSON: whatever else a stored action holds, a newer
    /// binary wrote.
    pub(crate) const KEYS: [&'static str; 12] = [
        "source",
        "cwd",
        "prompt",
        "model",
        "effort",
        "permission",
        "acpAgent",
        "account",
        "title",
        "reportTo",
        "statusReceipts",
        "afterRun",
    ];

    /// A start of `prompt` in `cwd` on `source`, with no flag and no start
    /// option set.
    pub fn new(source: Source, cwd: String, prompt: String) -> Self {
        Self {
            source,
            cwd,
            prompt,
            model: Nullable(None),
            effort: Nullable(None),
            permission: Nullable(None),
            acp_agent: Optional::default(),
            account: Optional::default(),
            title: Optional::default(),
            report_to: Optional::default(),
            status_receipts: Optional::default(),
            after_run: Optional::default(),
        }
    }

    /// Whether any of the start options beyond a scheduled task's fields is
    /// set: an ACP agent, a login, a title, a `reportTo`, receipts turned off
    /// or `afterRun: archive`. A schedule that sets one is not one the
    /// scheduled-task routes, or an older build, can represent.
    pub fn uses_start_options(&self) -> bool {
        !self.acp_agent.is_none()
            || !self.account.is_none()
            || !self.title.is_none()
            || !self.report_to.is_none()
            || self.status_receipts.0 == Some(false)
            || self.after_run.0.unwrap_or_default() != ScheduleAfterRun::Keep
    }
}

/// Send `message` to `target`, as `send_message` does, on the session's own
/// login, model and permission mode. One whose agent is not running is started
/// for it, and a busy one gets it once its turn is over.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct SendMessageAction {
    /// The session, `<source>/<id>`. An agent's name is taken as well, and the
    /// ref it stands for then is what is stored.
    pub target: String,
    /// The message, at most 16 KiB.
    pub message: String,
    /// What to do while the session is busy; `queue` when absent.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub if_busy: Optional<ScheduleIfBusy>,
}

impl SendMessageAction {
    /// The keys it has in JSON, as [`StartSessionAction::KEYS`].
    pub(crate) const KEYS: [&'static str; 3] = ["target", "message", "ifBusy"];

    /// `message` to `target`, waiting its turn there.
    pub fn new(target: String, message: String) -> Self {
        Self {
            target,
            message,
            if_busy: Optional::default(),
        }
    }
}

/// What a schedule does with its message while the session it goes to is busy:
/// a turn going on, messages waiting, or a permission or a question open.
///
/// With either, a run whose schedule's last message still waits in that
/// session's queue sends none: there is never more than one of them there.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleIfBusy {
    /// Put it at the end of the session's queue.
    #[default]
    Queue,
    /// Skip this run and record why.
    Skip,
}

/// What becomes of a session a schedule started, once its first turn is over.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleAfterRun {
    /// It stays, as any session does.
    #[default]
    Keep,
    /// It is archived a minute after its first turn ends, if it is idle then
    /// (not working, nothing queued, nothing waiting for an answer), with the
    /// checks `archive_session` makes and never by force. If it is not idle,
    /// it is tried again a minute after each later turn ends, for a day. While
    /// a session that reports to it has not finished, or its own status
    /// receipt has not been handed over, it is looked at again every minute.
    Archive,
}

/// Where archiving a run's session after its first turn has got to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleRunArchive {
    /// Waiting for a turn to end and the minute after it to pass.
    Pending,
    /// Archived.
    Archived,
    /// Not archived within a day of the run; no longer tried.
    GaveUp,
}

/// How a run came about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleRunTrigger {
    /// Its time came.
    Timer,
    /// Someone asked for it now.
    Manual,
    /// Its time went by while the server was down, and it is being made up.
    CatchUp,
}

/// What a run did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleRunStatus {
    /// A session was started; it is `sessionRef`.
    Started,
    /// Its message was handed to the session `sessionRef`, which took it up at
    /// once.
    Delivered,
    /// Its message was put in the queue of the session `sessionRef`. It says
    /// how that was then, and does not change once the message's turn comes.
    Queued,
    /// The previous run's session was still working and `overlap` is `skip`;
    /// or, for a message, its session was busy and `ifBusy` is `skip`, or the
    /// schedule's last one still waits there. `warning` says which.
    SkippedBusy,
    /// The time went by unattended and the schedule does not make it up.
    SkippedMissed,
    /// Nothing could be started or sent; `error` says why.
    Failed,
}

impl ScheduleRunStatus {
    /// The column value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Started => "started",
            Self::Delivered => "delivered",
            Self::Queued => "queued",
            Self::SkippedBusy => "skipped_busy",
            Self::SkippedMissed => "skipped_missed",
            Self::Failed => "failed",
        }
    }

    /// Whether it did what its schedule is for: such a run counts toward
    /// `maxRuns`.
    pub fn is_done(self) -> bool {
        matches!(self, Self::Started | Self::Delivered | Self::Queued)
    }

    /// A column value this binary knows.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "started" => Some(Self::Started),
            "delivered" => Some(Self::Delivered),
            "queued" => Some(Self::Queued),
            "skipped_busy" => Some(Self::SkippedBusy),
            "skipped_missed" => Some(Self::SkippedMissed),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

/// How the first turn of a started session ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleRunOutcome {
    /// The turn finished cleanly.
    Completed,
    /// The turn ended with an error, or was stopped.
    Error,
    /// The session's process went away without its turn ending.
    Exited,
}

impl ScheduleRunOutcome {
    /// The column value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Error => "error",
            Self::Exited => "exited",
        }
    }

    /// A column value this binary knows.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "completed" => Some(Self::Completed),
            "error" => Some(Self::Error),
            "exited" => Some(Self::Exited),
            _ => None,
        }
    }
}

/// One time a schedule's time came, or someone ran it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleRun {
    /// Stable id, a uuid v4; also the `run` the session's first message names.
    pub run_id: String,
    /// The schedule it belongs to.
    pub schedule_id: String,
    /// The moment it was for, ISO-8601.
    pub scheduled_for: String,
    /// When the scheduler acted on it, ISO-8601.
    pub fired_at: String,
    /// How it came about.
    pub trigger: ScheduleRunTrigger,
    /// What it did.
    pub status: ScheduleRunStatus,
    /// How far after `scheduledFor` it fired, in milliseconds.
    pub late_by_ms: u64,
    /// The session it started, or sent its message to, `<source>/<id>`.
    pub session_ref: Nullable<String>,
    /// The id of its message in that session's queue.
    pub qid: Nullable<String>,
    /// How the first turn of a session it started ended, once it has.
    pub outcome: Nullable<ScheduleRunOutcome>,
    /// When that first turn ended, ISO-8601.
    pub finished_at: Nullable<String>,
    /// From `firedAt` to `finishedAt`, in milliseconds.
    pub duration_ms: Nullable<u64>,
    /// Why the run failed, or what went wrong in its first turn, for a person
    /// to read.
    pub error: Nullable<String>,
    /// Something worth knowing beside that, such as a `reportTo` that was
    /// archived when it started, why a message was not sent, or that the
    /// session to be told of a failure was not.
    pub warning: Nullable<String>,
    /// For `afterRun: archive`, where archiving the session has got to.
    pub archive: Nullable<ScheduleRunArchive>,
    /// For `afterRun: archive`, why the session was not archived at the last
    /// try.
    pub archive_error: Nullable<String>,
}

/// What a schedule that needs approval is waiting for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleApproval {
    /// Who asked for it, `<source>/<id>` for a session.
    pub asked_by: String,
    /// When, ISO-8601.
    pub asked_at: String,
    /// What was changed since a person last had a say: `created` for a new
    /// schedule, else the fields. `state` is one that was completed or expired
    /// and goes on again, `runCount` one whose runs are counted anew.
    pub changed: Vec<String>,
    /// The state it has once it is approved.
    pub then: ScheduleStatus,
}

/// The body of `POST /api/schedules/{id}/approve`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScheduleApprove {
    /// The `updatedAt` of the schedule as the person read it. One that has
    /// changed since is refused.
    pub updated_at: String,
}

/// What becomes of an approved schedule's time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleApprovedRun {
    /// It runs at `nextRunAt`.
    Scheduled,
    /// Its time went by while it waited, and is made up now.
    Now,
    /// Its time went by while it waited, and is not made up.
    Missed,
    /// It has no time to come: it is switched off, or done.
    Never,
}

/// The answer of `POST /api/schedules/{id}/approve`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleApproved {
    /// The schedule, approved.
    pub schedule: Schedule,
    /// What becomes of its time.
    pub run: ScheduleApprovedRun,
}

/// One schedule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct Schedule {
    /// Stable id, a uuid v4.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Where it is in its life.
    pub state: ScheduleStatus,
    /// When it fires.
    pub trigger: ScheduleTrigger,
    /// The most a recurring schedule's runs are moved after their time, in
    /// seconds: each schedule is moved by a fixed amount within it, taken from
    /// its id, so runs set for the same minute do not all start at once.
    pub jitter_seconds: u32,
    /// What it does.
    pub action: ScheduleAction,
    /// What happens while the previous run's session is still working.
    pub overlap: ScheduleOverlap,
    /// What happens to a time that went by while the server was down.
    pub missed: ScheduleMissed,
    /// When a recurring schedule stops, ISO-8601.
    pub expires_at: Nullable<String>,
    /// How many sessions a recurring schedule starts, or messages it sends,
    /// before it is done.
    pub max_runs: Nullable<u32>,
    /// How many its time has started or sent so far (manual runs are not
    /// counted).
    pub run_count: u32,
    /// A task made by the scheduled-task routes, or brought over from them.
    /// It starts exactly as those tasks always have: an unset model, effort or
    /// permission is left to the CLI's own default, and the prompt is sent as
    /// written. Otherwise an unset permission is the provider's safe mode, an
    /// unset model and effort New Session's defaults, and the prompt arrives in
    /// an envelope that says which schedule and run sent it. Never one that
    /// sends a message.
    pub legacy_start: bool,
    /// The session that created it, `<source>/<id>`, or `null` for a person.
    pub created_by: Nullable<String>,
    /// What it is waiting for, while `state` is `needs_approval`.
    pub approval: Nullable<ScheduleApproval>,
    /// The session told when its runs start to fail, `<source>/<id>`.
    pub notify_on_failure: Nullable<String>,
    /// When it was created, ISO-8601.
    pub created_at: String,
    /// When its definition last changed, ISO-8601. No two changes of a
    /// schedule have the same.
    pub updated_at: String,
    /// When it next fires, ISO-8601, or `null` when it will not.
    pub next_run_at: Nullable<String>,
    /// When it completed or expired, ISO-8601. Such a schedule is removed,
    /// with its runs, ninety days later.
    pub finished_at: Nullable<String>,
    /// Why it cannot be scheduled (an expression that no longer parses, or one
    /// that never comes round), for a person to read.
    pub problem: Nullable<String>,
    /// The newest run.
    pub last_run: Nullable<ScheduleRun>,
}

/// `GET /api/schedules`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
pub struct ScheduleList {
    /// Every schedule this binary understands, oldest first.
    pub schedules: Vec<Schedule>,
    /// How many there are.
    pub total: usize,
    /// The schedules it does not, oldest first: a newer version wrote them,
    /// and they do not run here.
    pub unsupported: Vec<UnsupportedSchedule>,
}

/// A schedule that uses something this version does not know. It is kept as it
/// is and does not run; it can only be deleted. A version that knows it runs it
/// again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
pub struct UnsupportedSchedule {
    /// Stable id, a uuid v4.
    pub id: String,
    /// Display name.
    pub name: String,
    /// What is not known, each as a path into the schedule, with the value
    /// where it is the value that is not known: `action.timezone`,
    /// `overlap "queue"`.
    pub unknown: Vec<String>,
    /// The same as a sentence, for a person to read.
    pub reason: String,
}

/// `GET /api/schedules/{id}/runs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
pub struct ScheduleRunList {
    /// Newest first.
    pub runs: Vec<ScheduleRun>,
}

/// The query of `GET /api/schedules/{id}/runs`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleRunsQuery {
    /// How many, at most 100; 20 when absent.
    pub limit: Option<u32>,
    /// Only runs fired before this moment (RFC 3339), for paging back.
    pub before: Option<String>,
}

/// The body of `POST /api/schedules`.
///
/// A field this version does not know is refused, here, in the trigger and in
/// the action: a schedule stored without it would run as something nobody
/// asked for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScheduleCreate {
    /// Display name; blank or missing becomes `schedule N`.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub name: Optional<String>,
    /// When it fires.
    #[serde(deserialize_with = "whole_trigger")]
    pub trigger: ScheduleTrigger,
    /// What it does.
    #[serde(deserialize_with = "whole_action")]
    pub action: ScheduleAction,
    /// Whether it starts active. Defaults to `true`.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub enabled: Optional<bool>,
    /// 0 to 900; a recurring schedule only. Defaults to 0.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub jitter_seconds: Optional<u32>,
    /// Defaults to `skip`; the only one there is for a message.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub overlap: Optional<ScheduleOverlap>,
    /// Defaults to `skip` for a recurring schedule and `run_once` for a
    /// one-shot.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub missed: Optional<ScheduleMissed>,
    /// When a recurring schedule stops, RFC 3339 with an offset.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub expires_at: Optional<String>,
    /// How many sessions a recurring schedule starts, or messages it sends,
    /// before it is done.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub max_runs: Optional<u32>,
    /// The session to tell, with a message, when its runs start to fail: one
    /// could not start its session or send its message, or started one whose
    /// `reportTo` is archived. It is told once, and again when the reason is
    /// another or after a run that worked. A run by hand tells nobody.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub notify_on_failure: Optional<String>,
}

/// The body of `PATCH /api/schedules/{id}`; every field is a patch.
///
/// Changing `trigger`, or switching the schedule back on, reschedules it from
/// now; switching on a completed or expired one starts it over. A field this
/// version does not know is refused, as in the body of a create.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScheduleUpdate {
    /// New display name; a blank one is ignored.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub name: Optional<String>,
    /// New trigger.
    #[serde(default, deserialize_with = "whole_trigger_if_any", skip_serializing_if = "Optional::is_none")]
    pub trigger: Optional<ScheduleTrigger>,
    /// New action, whole.
    #[serde(default, deserialize_with = "whole_action_if_any", skip_serializing_if = "Optional::is_none")]
    pub action: Optional<ScheduleAction>,
    /// Switch it on or off.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub enabled: Optional<bool>,
    /// New jitter.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub jitter_seconds: Optional<u32>,
    /// New overlap rule.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub overlap: Optional<ScheduleOverlap>,
    /// New missed-time rule.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub missed: Optional<ScheduleMissed>,
    /// New end; `""` clears it.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub expires_at: Optional<String>,
    /// New run limit; `0` clears it.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub max_runs: Optional<u32>,
    /// Another session to tell of failures; `""` clears it.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub notify_on_failure: Optional<String>,
}

/// A trigger from a request: one of the two fields, and no other. A stored one
/// is read more leniently ([`super::compat`]).
///
/// The errors here and in [`whole_action`] name no field: what a request says
/// is not repeated to whoever sent it ([`droppen_http::extract::ApiJson`]).
fn whole_trigger<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<ScheduleTrigger, D::Error> {
    use serde::de::Error;
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Given {
        cron: Option<String>,
        at: Option<String>,
    }
    match Given::deserialize(deserializer)? {
        Given { cron: Some(cron), at: None } => Ok(ScheduleTrigger::Cron(cron)),
        Given { cron: None, at: Some(at) } => Ok(ScheduleTrigger::At(at)),
        _ => Err(D::Error::custom(ONE_FIELD)),
    }
}

/// [`whole_trigger`], for a field that may be left out.
fn whole_trigger_if_any<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Optional<ScheduleTrigger>, D::Error> {
    #[derive(Deserialize)]
    struct Whole(#[serde(deserialize_with = "whole_trigger")] ScheduleTrigger);
    Ok(Optional(Option::<Whole>::deserialize(deserializer)?.map(|Whole(trigger)| trigger)))
}

/// An action from a request, refused when it holds a field this version does
/// not know. A stored one is read more leniently ([`super::compat`]).
fn whole_action<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<ScheduleAction, D::Error> {
    use serde::de::Error;
    let given = Value::deserialize(deserializer)?;
    let action = serde_json::from_value(given.clone()).map_err(D::Error::custom)?;
    match compat::knows_action(&given, &action) {
        true => Ok(action),
        false => Err(D::Error::custom("unknown field in the action")),
    }
}

/// [`whole_action`], for a field that may be left out.
fn whole_action_if_any<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Optional<ScheduleAction>, D::Error> {
    #[derive(Deserialize)]
    struct Whole(#[serde(deserialize_with = "whole_action")] ScheduleAction);
    Ok(Optional(Option::<Whole>::deserialize(deserializer)?.map(|Whole(action)| action)))
}

/* ── the payload column ──────────────────────────────────────────────── */

/// Who a schedule is from, where that was not a person, and whom its failures
/// are told to. Its keys stand beside those of the [`Body`] it is part of, and
/// what a run does not depend on them: each is in [`Body::ignorable`] where it
/// is written.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Parties {
    /// See [`Schedule::created_by`].
    pub created_by: Option<String>,
    /// The key the session gave for that, so that asking again does not make a
    /// second one.
    pub create_key: Option<String>,
    /// Who last wrote the message or whom it goes to, for an action that sends
    /// one: `user` for a person, a session's ref, or that of a plugin or the
    /// cloud's sync. The message's envelope says it. `None` for an action that
    /// sends none; beside one that does, nobody noted who wrote it, and that is
    /// not to be taken for a person.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub written_by: Option<String>,
    /// See [`Schedule::notify_on_failure`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notify_on_failure: Option<String>,
    /// What that session was last told is wrong, less what differs from one
    /// time to the next (`failure_notice`); `None` once a run worked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub told_failure: Option<String>,
}

/// A schedule's `payload`: its definition, and the store's own bookkeeping.
///
/// Every field has a default, because a row is read field by field rather
/// than refused whole, and `extra` keeps whatever keys a newer binary wrote so
/// that this one writes them back untouched.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Body {
    /// Display name.
    pub name: String,
    /// A [`ScheduleTrigger`], as JSON.
    pub trigger: Value,
    /// See [`Schedule::jitter_seconds`].
    pub jitter_seconds: u32,
    /// A [`ScheduleAction`], as JSON.
    pub action: Value,
    /// `skip` when absent, the safe reading.
    pub overlap: Option<ScheduleOverlap>,
    /// `skip` when absent.
    pub missed: Option<ScheduleMissed>,
    /// See [`Schedule::expires_at`].
    pub expires_at: Option<String>,
    /// See [`Schedule::max_runs`].
    pub max_runs: Option<u32>,
    /// See [`Schedule::run_count`].
    pub run_count: u32,
    /// See [`Schedule::legacy_start`].
    pub legacy_start: bool,
    /// Whether `scheduled_tasks` holds this schedule's row for an older
    /// binary. Written in the same transaction as that row, so a mirrored
    /// schedule whose row is gone was deleted by that binary.
    pub mirrored: bool,
    /// When it was created, ISO-8601.
    pub created_at: String,
    /// When its definition last changed, ISO-8601.
    pub updated_at: String,
    /// When it completed or expired, ISO-8601.
    pub finished_at: Option<String>,
    /// See [`Schedule::problem`].
    pub problem: Option<String>,
    /// When the problem was found, ISO-8601.
    pub problem_at: Option<String>,
    /// See [`Schedule::approval`]. A binary that does not know it does not run
    /// the schedule.
    pub approval: Option<ScheduleApproval>,
    /// Who it is from.
    #[serde(flatten)]
    pub parties: Parties,
    /// The paths (`action.note`) of keys a binary that does not know them may
    /// ignore: the schedule runs the same without them. Only the server writes
    /// it, never a request. This release names the keys of [`Parties`] where it
    /// writes them.
    pub ignorable: Vec<String>,
    /// Keys a newer binary wrote, kept as they are.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Body {
    /// Whether `key` is one this binary has, and not one [`Body::extra`] keeps.
    pub(crate) fn has_key(key: &str) -> bool {
        let alone = Map::from_iter([(key.to_string(), Value::Null)]);
        !serde_json::from_value::<Self>(Value::Object(alone)).is_ok_and(|body| body.extra.contains_key(key))
    }

    /// The trigger, if it is of a kind this binary knows. Whether it knows
    /// all of it is [`compat::read`]'s to say.
    pub fn trigger(&self) -> Option<ScheduleTrigger> {
        let mut known = self
            .trigger
            .as_object()?
            .iter()
            .filter_map(|(key, value)| ScheduleTrigger::of_key(key, value));
        let trigger = known.next()?;
        known.next().is_none().then_some(trigger)
    }

    /// The action, if it is of a kind this binary knows. Whether it knows all
    /// of it is [`compat::read`]'s to say.
    pub fn action(&self) -> Option<ScheduleAction> {
        serde_json::from_value(self.action.clone()).ok()
    }

    /// Replace the trigger. What only a newer binary knows of it, and says may
    /// be ignored, stays ([`compat::carry_over`]).
    pub fn set_trigger(&mut self, trigger: &ScheduleTrigger) {
        let mut new = serde_json::to_value(trigger).unwrap_or(Value::Null);
        compat::carry_over("trigger", &self.trigger, &mut new, &self.ignorable);
        self.trigger = new;
    }

    /// Replace the action. What only a newer binary knows of it, and says may
    /// be ignored, stays ([`compat::carry_over`]).
    pub fn set_action(&mut self, action: &ScheduleAction) {
        let mut new = serde_json::to_value(action).unwrap_or(Value::Null);
        compat::carry_over("action", &self.action, &mut new, &self.ignorable);
        self.action = new;
    }

    /// Note which session created the schedule, and under which key.
    pub fn set_created_by(&mut self, who: &str, key: Option<&str>) {
        self.parties.created_by = Some(who.to_string());
        self.parties.create_key = key.map(str::to_string);
        self.may_ignore("createdBy");
        self.may_ignore("createKey");
    }

    /// Note who wrote the message or whom it goes to; `None` where the action
    /// sends none.
    pub fn set_written_by(&mut self, who: Option<&str>) {
        self.parties.written_by = who.map(str::to_string);
        self.ignorable_while("writtenBy", who.is_some());
    }

    /// Set the session its failures are told to. Another one has been told
    /// nothing yet.
    pub fn set_notify_on_failure(&mut self, session: Option<&str>) {
        if self.parties.notify_on_failure.as_deref() != session {
            self.set_told_failure(None);
        }
        self.parties.notify_on_failure = session.map(str::to_string);
        self.ignorable_while("notifyOnFailure", session.is_some());
    }

    /// Note what that session was told is wrong; `None` for nothing.
    pub fn set_told_failure(&mut self, what: Option<String>) {
        self.ignorable_while("toldFailure", what.is_some());
        self.parties.told_failure = what;
    }

    /// Say that a binary that does not know the key at `path` may ignore it.
    fn may_ignore(&mut self, path: &str) {
        if !self.ignorable.iter().any(|ignorable| ignorable == path) {
            self.ignorable.push(path.to_string());
        }
    }

    /// [`Body::may_ignore`] while the key at `path` is there, and not after.
    fn ignorable_while(&mut self, path: &str, there: bool) {
        match there {
            true => self.may_ignore(path),
            false => self.ignorable.retain(|ignorable| ignorable != path),
        }
    }

    /// The overlap rule, `skip` when unset.
    pub fn overlap(&self) -> ScheduleOverlap {
        self.overlap.unwrap_or(ScheduleOverlap::Skip)
    }

    /// The missed-time rule, `skip` when unset.
    pub fn missed(&self) -> ScheduleMissed {
        self.missed.unwrap_or(ScheduleMissed::Skip)
    }

    /// Whether its runs go to `session`: with their message, their status
    /// receipts, or the notice that one failed.
    pub fn addresses(&self, session: &str) -> bool {
        let by_its_action = match self.action() {
            Some(ScheduleAction::StartSession(start)) => start.report_to.0.as_deref() == Some(session),
            Some(ScheduleAction::SendMessage(send)) => send.target == session,
            None => false,
        };
        by_its_action || self.parties.notify_on_failure.as_deref() == Some(session)
    }

    /// The `action_kind` column: the action's own tag, whichever binary wrote it.
    pub fn action_kind(&self) -> String {
        self.action.get("kind").and_then(Value::as_str).unwrap_or_default().to_string()
    }

    /// The `target_ref` column: the session an action is addressed to, when it
    /// is addressed to one.
    pub fn target_ref(&self) -> Option<String> {
        self.action.get("target").and_then(Value::as_str).map(str::to_owned)
    }
}

/// A run's `payload`: what is not a column.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RunBody {
    /// How it came about; `timer` when absent.
    pub trigger: Option<ScheduleRunTrigger>,
    /// See [`ScheduleRun::late_by_ms`].
    pub late_by_ms: u64,
    /// See [`ScheduleRun::qid`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qid: Option<String>,
    /// See [`ScheduleRun::error`].
    pub error: Option<String>,
    /// See [`ScheduleRun::warning`].
    pub warning: Option<String>,
    /// See [`ScheduleRun::archive`].
    pub archive: Option<ScheduleRunArchive>,
    /// When the next try to archive is due, in epoch milliseconds: a minute
    /// after a turn ended, or after a try that found the session still waited
    /// on. `None` while waiting for a turn to end.
    pub archive_due_ms: Option<i64>,
    /// See [`ScheduleRun::archive_error`].
    pub archive_error: Option<String>,
    /// Keys a newer binary wrote, kept as they are.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_trigger_is_one_key_naming_its_kind() {
        assert_eq!(
            serde_json::to_value(ScheduleTrigger::Cron("0 9 * * *".into())).expect("json"),
            serde_json::json!({"cron": "0 9 * * *"})
        );
        assert_eq!(
            serde_json::from_value::<ScheduleTrigger>(serde_json::json!({"at": "2027-03-12T00:00:00Z"})).expect("parse"),
            ScheduleTrigger::At("2027-03-12T00:00:00Z".into())
        );
    }

    #[test]
    fn an_action_is_tagged_with_its_kind() {
        let action = ScheduleAction::StartSession(StartSessionAction {
            permission: Nullable(Some("auto".into())),
            ..StartSessionAction::new(Source::Claude, "/tmp".into(), "go".into())
        });
        let json = serde_json::to_value(&action).expect("json");
        assert_eq!(json["kind"], "start_session");
        assert_eq!(json["permission"], "auto");
        assert_eq!(serde_json::from_value::<ScheduleAction>(json).expect("round trip"), action);
        let unset: ScheduleAction =
            serde_json::from_value(serde_json::json!({"kind": "start_session", "source": "codex", "cwd": "/w", "prompt": "p"}))
                .expect("optional flags");
        let ScheduleAction::StartSession(unset) = unset else { panic!("a start") };
        assert_eq!(unset.model, Nullable(None));
    }

    /// A newer binary's schedule stays whole through this one: its unknown
    /// keys are written back, and an action of a kind this binary has never
    /// heard of is held as it was rather than read as something it is not.
    #[test]
    fn a_body_keeps_what_a_newer_binary_wrote() {
        let raw = serde_json::json!({
            "name": "later",
            "trigger": {"cron": "0 9 * * *"},
            "action": {"kind": "wave_at", "target": "claude/abc", "message": "hi"},
            "quietHours": {"from": "22:00"},
        });
        let body: Body = serde_json::from_value(raw.clone()).expect("a body");
        assert_eq!(body.action(), None, "not an action this binary runs");
        assert_eq!(body.action_kind(), "wave_at");
        assert_eq!(body.target_ref().as_deref(), Some("claude/abc"));
        let back = serde_json::to_value(&body).expect("json");
        assert_eq!(back["quietHours"], raw["quietHours"]);
        assert_eq!(back["action"], raw["action"]);
    }

    #[test]
    fn a_body_missing_its_rules_reads_the_safe_ones() {
        let body: Body = serde_json::from_value(serde_json::json!({"name": "x"})).expect("a body");
        assert_eq!(body.overlap(), ScheduleOverlap::Skip, "a run never piles onto a busy session by default");
        assert_eq!(body.missed(), ScheduleMissed::Skip);
    }

    #[test]
    fn every_status_round_trips_through_its_column() {
        for status in [
            ScheduleStatus::Active,
            ScheduleStatus::Paused,
            ScheduleStatus::Completed,
            ScheduleStatus::Expired,
            ScheduleStatus::NeedsApproval,
        ] {
            assert_eq!(ScheduleStatus::parse(status.as_str()), Some(status));
        }
        assert_eq!(ScheduleStatus::parse("suspended"), None, "a newer binary's state is not guessed at");
        for status in [
            ScheduleRunStatus::Started,
            ScheduleRunStatus::Delivered,
            ScheduleRunStatus::Queued,
            ScheduleRunStatus::SkippedBusy,
            ScheduleRunStatus::SkippedMissed,
            ScheduleRunStatus::Failed,
        ] {
            assert_eq!(ScheduleRunStatus::parse(status.as_str()), Some(status));
        }
        for outcome in [ScheduleRunOutcome::Completed, ScheduleRunOutcome::Error, ScheduleRunOutcome::Exited] {
            assert_eq!(ScheduleRunOutcome::parse(outcome.as_str()), Some(outcome));
        }
    }
}
