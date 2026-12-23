//! Schedules: at a time, or every time an expression comes round, do something.
//!
//! The something is a [`model::ScheduleAction`]: starting a new session in a
//! directory with a prompt, or sending a message to a session that is there.
//! The action is an enum, and the store keeps its kind and its target as
//! columns, so another can be added without moving any data. A schedule is
//! either recurring (a cron expression) or a one-shot (a moment), and every
//! time it is acted on leaves a run ([`model::ScheduleRun`]): what was due,
//! what happened, the session it started and how that session's first turn
//! ended, or the session it sent its message to.
//!
//! # Which CLI
//!
//! Which one a schedule runs is a field on it, because
//! [`droppen_provider::ProviderRegistry::start_new_session`] already takes a [`Source`] and there is
//! nothing about a timer that prefers one. They differ in three places, all of
//! them handled rather than papered over — the flag values each accepts (see
//! [`droppen_provider::models::Models::accepted_efforts`] and
//! [`droppen_provider::models::Models::permission_is_known`]), what "still busy" means (see
//! [`runner`]), and the fact that only a claude spawn is decorated with the
//! `rh-notify` skill, so a codex session started by a schedule cannot nudge a
//! phone from inside itself. The scheduler's *own* failures are reported
//! either way.
//!
//! # Missed times
//!
//! A time that went by while the server was down is not made up unless the
//! schedule asks for it, and a one-shot does by default; see [`timing`].
//!
//! # Layout
//!
//! * [`model`] — the wire shapes and the stored body;
//! * [`approval`] — when a schedule waits for a person's yes, and what gives it;
//! * [`audit`] — who did what to which schedule;
//! * [`compat`] — what of a stored schedule only a newer binary knows, and why
//!   it then does not run;
//! * [`store`] — the rows, and what they mean;
//! * [`legacy`] — the tasks of the routes before schedules, kept for the
//!   binary before this one, and taken in when this one starts;
//! * [`timing`] — next times, jitter, and what a tick does about a time;
//! * [`cron`] — the expression;
//! * [`launch`] — how a run starts its session;
//! * [`message`] — how a run sends its message;
//! * [`failure_notice`] — how a session hears that the runs of a schedule fail;
//! * [`phone`] — what of a schedule a person's phone shows, and the notice that
//!   one waits for approval;
//! * [`runner`] — the five-second loop, and everything it does when a
//!   schedule is due;
//! * [`alerts`] — how a started session's first turn is told to its run;
//! * [`mod@api`] — the schedule routes;
//! * this file — the scheduled-task routes, which are schedules seen the way
//!   they always were, and what both sets of routes share.
//!
//! # Why the list is this instance's own
//!
//! `<data>/instances/<name>/state.db`, this instance's own database. A shared
//! list would not merely be confusing: every server running on the machine
//! would read the same list and every one of them would fire it, so two
//! instances would mean two sessions per tick, each unaware of the other's.
//! The list is a thing a server *acts on*, which makes it ownership state,
//! and ownership state belongs to the instance that holds the lock.
//!
//! `0600`, because a prompt is content the user wrote and a `cwd` names their
//! source tree: the database is kept `0600` by `Db::keep_to_ourselves`, and
//! nothing here writes a plaintext copy beside it.

pub(crate) mod after_run;
pub mod alerts;
pub mod api;
pub(crate) mod approval;
pub(crate) mod audit;
pub(crate) mod compat;
pub mod cron;
pub(crate) mod failure_notice;
pub(crate) mod launch;
pub(crate) mod legacy;
pub(crate) mod message;
pub mod model;
pub(crate) mod phone;
pub mod runner;
pub(crate) mod store;
#[cfg(test)]
pub(crate) mod testing;
pub(crate) mod timing;

use std::sync::Arc;
use std::time::SystemTime;

use futures_util::future::BoxFuture;
use gotcha::axum::extract::FromRef;
use gotcha::{api, GotchaRouter, Json, Schematic, State};
use serde::{Deserialize, Serialize};

use droppen_base::time::iso8601;
use droppen_http::error::ApiError;
use droppen_http::extract::{ApiJson, ApiPath};
use droppen_http::openapi_ext::{Nullable, Optional};
use droppen_http::SendResult;
use droppen_instance::paths::Paths;
use droppen_sessions::Source;

use crate::agents;
pub use crate::credential_settings::PrimaryCaller;

use approval::{Write, Writer};
use model::{Body, ScheduleAction, ScheduleMissed, ScheduleOverlap, ScheduleStatus, ScheduleTrigger, StartSessionAction};
use store::{ms, ms_of, Stored};

/// How long a display name may be, in characters.
const MAX_NAME: usize = 100;

/* ── the scheduled-task wire shapes ──────────────────────────────────── */

/// What became of a task the last time the scheduler acted on it.
///
/// An enum rather than the free text it started as, and the deviation is the
/// point: the web draws a coloured dot from this and a translated line beside
/// it, and a string like `"skipped (busy)"` can be neither coloured nor
/// translated. What the *user* needs to read lives in `lastError`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub enum TaskStatus {
    /// A session was started. Its id is in `lastSessionId`.
    Ok,
    /// The previous session was still working, and `skipIfBusy` is on.
    SkippedBusy,
    /// The due time went by while nothing was running it — a suspended laptop,
    /// most often. Deliberately not made up afterwards; see the module docs.
    SkippedMissed,
    /// The CLI could not be started at all. `lastError` says why.
    Failed,
    /// The stored expression does not parse, so the task can never fire.
    InvalidExpression,
}

// None of the [`Nullable`] fields below carries `#[serde(default)]`, unlike the
// sibling stores': gotcha's derive reads serde's attributes, and one there makes
// the field *optional* as well as nullable — `string | null | undefined` in the
// generated TypeScript, for fields that are always written. Nothing needs the
// default: this type is only ever deserialized field by field, by `legacy::task_at`.
/// One scheduled task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledTask {
    /// Stable id, a uuid v4.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Whether the runner looks at it at all.
    pub enabled: bool,
    /// Which CLI the run starts.
    pub source: Source,
    /// The five-field cron expression, read in the server's local time zone.
    /// See [`cron`] for why that zone and not UTC.
    pub expr: String,
    /// Working directory the session starts in, already resolved and checked to
    /// be a directory when it was stored.
    pub cwd: String,
    /// The first — and, for this feature, only — prompt.
    pub prompt: String,
    /// `--model`, or `null` for the CLI's own default.
    pub model: Nullable<String>,
    /// Reasoning effort, or `null`.
    pub effort: Nullable<String>,
    /// Permission / sandbox mode, or `null`.
    pub permission: Nullable<String>,
    /// Skip this run when the session the last one made is still busy.
    ///
    /// On by default. remote-hand's queue never refuses a message — it waits — so
    /// without this a half-hourly task whose sessions take forty minutes would
    /// quietly build a backlog that only ever grows.
    pub skip_if_busy: bool,
    /// When it was created, ISO-8601.
    pub created_at: String,
    /// When it last changed, ISO-8601.
    pub updated_at: String,
    /// When it next fires, ISO-8601, or `null` while it is disabled or unusable.
    pub next_run_at: Nullable<String>,
    /// When the scheduler last acted on it, ISO-8601 — which is not the same as
    /// "last ran": a skip is an action and sets this too.
    pub last_run_at: Nullable<String>,
    /// What that action was.
    pub last_status: Nullable<TaskStatus>,
    /// The detail behind a `failed` or `invalidExpression`, for a person to read.
    pub last_error: Nullable<String>,
    /// The session the last successful run started, and the one `skipIfBusy`
    /// asks about.
    pub last_session_id: Nullable<String>,
}

/// The scheduled-task list response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Schematic)]
pub struct ScheduledTaskList {
    /// Every task, in file order.
    pub tasks: Vec<ScheduledTask>,
}

/// The body of `POST /api/scheduled-tasks`.
///
/// The four required fields are the ones a task cannot be invented without; the
/// rest are [`Optional`] rather than `Option` throughout, because the contract is
/// zod's `.optional()` and a plain `Option` would document `T | null`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledTaskCreate {
    /// Display name; blank or missing becomes `task N`.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub name: Optional<String>,
    /// Which CLI to start.
    pub source: Source,
    /// The five-field cron expression.
    pub expr: String,
    /// Working directory; must exist and be under the home directory.
    pub cwd: String,
    /// The prompt the session starts with.
    pub prompt: String,
    /// Whether it starts enabled. Defaults to `true`: a task nobody asked to be
    /// dormant was created to run.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub enabled: Optional<bool>,
    /// `--model`.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub model: Optional<String>,
    /// Reasoning effort.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub effort: Optional<String>,
    /// Permission / sandbox mode.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub permission: Optional<String>,
    /// Skip a run whose predecessor is still busy. Defaults to `true`.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub skip_if_busy: Optional<bool>,
}

/// The body of `PATCH /api/scheduled-tasks/{id}`; every field is a patch.
///
/// An empty string in `model`, `effort` or `permission` clears it back to the
/// CLI's own default — the one thing an absent field cannot express, and the
/// only way a user who set a model once can unset it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledTaskUpdate {
    /// New display name; a blank one is ignored.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub name: Optional<String>,
    /// Switch which CLI the run starts. The flags are re-checked against it, so
    /// a `permission` the other CLI has never heard of is refused here rather
    /// than at the spawn.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub source: Optional<Source>,
    /// New cron expression. Reschedules from now.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub expr: Optional<String>,
    /// New working directory; checked exactly as on create.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub cwd: Optional<String>,
    /// New prompt.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub prompt: Optional<String>,
    /// Start or stop looking at it. Enabling reschedules from now, so a task
    /// switched back on does not immediately fire for a time that has passed.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub enabled: Optional<bool>,
    /// `--model`; `""` clears it.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub model: Optional<String>,
    /// Reasoning effort; `""` clears it.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub effort: Optional<String>,
    /// Permission / sandbox mode; `""` clears it.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub permission: Optional<String>,
    /// Whether to skip a run whose predecessor is still busy.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub skip_if_busy: Optional<bool>,
}

/* ── shared by both sets of routes ───────────────────────────────────── */

/// A fresh uuid v4.
pub(crate) fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Now, in the format every other timestamp in this server uses.
pub(crate) fn now_iso() -> String {
    iso8601(SystemTime::now())
}

/// A trimmed, length-capped name, or `fallback` when nothing usable was given.
pub(crate) fn sanitize_name(value: Option<&str>, fallback: &str) -> String {
    let Some(value) = value else { return fallback.to_string() };
    let name: String = value.trim().chars().take(MAX_NAME).collect();
    if name.is_empty() {
        fallback.to_string()
    } else {
        name
    }
}

/// The directory a schedule's sessions start in, resolved and proven to exist.
///
/// Checked here, when the schedule is written, rather than when it fires: a
/// timer that discovers at three in the morning that its `cwd` was a typo has
/// nobody to tell, and the person who could fix it is asleep. The same two
/// checks `POST /api/sessions/new` makes, in the same order.
pub(crate) async fn validated_cwd(paths: &Paths, cwd: &str) -> Result<String, ApiError> {
    let resolved = droppen_workbench::files::resolve_safe(paths, Some(cwd)).map_err(|error| error.into_api("invalid working directory"))?;
    if !tokio::fs::metadata(&resolved).await.map(|meta| meta.is_dir()).unwrap_or(false) {
        return Err(ApiError::bad_request(format!("not a directory: {}", resolved.display())));
    }
    Ok(resolved.to_string_lossy().into_owned())
}

impl ScheduleState {
    /// The CLI a schedule is to run on, checked with the flags it will be handed.
    ///
    /// The CLI has to take scheduled runs, and that is checked first: the flags
    /// mean nothing to a CLI that runs none. A source no provider runs takes
    /// none. Then the flags ([`TaskFlagsExt::check_task_flags`]). Every route
    /// checks a schedule only through here, so none can store one on a CLI
    /// another would refuse.
    pub(crate) async fn check_cli(
        &self,
        source: Source,
        model: Option<&str>,
        effort: Option<&str>,
        permission: Option<&str>,
    ) -> Result<(), ApiError> {
        let providers = &self.drive.providers;
        let models = match providers.models(source) {
            // A CLI an older binary cannot name is not one these routes start:
            // an ACP session needs an agent they have no field for.
            Some(models) if providers.capabilities(source).schedules && legacy::task_source(source) => models,
            _ => return Err(ApiError::bad_request("scheduled tasks run on Claude Code or Codex")),
        };
        models.check_task_flags(source, model, effort, permission).await
    }
}

/// What a schedule asks of its CLI's [`droppen_provider::models::Models`].
trait TaskFlagsExt {
    /// The flag values, checked now rather than at the moment of the spawn, and
    /// checked against the CLI that will actually be handed them.
    ///
    /// Two layers, and they answer different questions:
    ///
    /// 1. **shape** — the composer's own check
    ///    ([`crate::routes::validate_flags`]), reused rather than restated so
    ///    the two surfaces cannot drift. These values become `argv`, and this is what
    ///    stops a `model` from reading as a flag. Identical for both CLIs, because
    ///    the hazard is.
    /// 2. **meaning** — whether *this* CLI takes that effort and that permission
    ///    mode. Not identical, and not something one rule can cover: claude's efforts
    ///    are a ladder that narrows per model and its permission modes are its own
    ///    five, while codex reads its rungs out of the cache the CLI writes and
    ///    names its sandbox modes differently. See [`droppen_provider::models::Models::accepted_efforts`]
    ///    for why a codex machine with no cache is let through.
    ///
    /// The second layer is what this feature is *for*. The composer has a person in
    /// front of it who can read a refusal and try again; a schedule at three in the
    /// morning has nobody, so the moment to refuse is while they are still looking at
    /// the form. The `model` itself is deliberately left to the shape check: both
    /// model lists are open by construction — claude's concrete ids come out of usage
    /// history, codex's out of a cache — so a model this machine has not run yet is
    /// not a model that does not exist.
    ///
    /// The routes reach it through [`ScheduleState::check_cli`], which refuses a
    /// CLI that runs no schedules first.
    fn check_task_flags<'a>(
        &'a self,
        source: Source,
        model: Option<&'a str>,
        effort: Option<&'a str>,
        permission: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), ApiError>>;
}

impl TaskFlagsExt for dyn droppen_provider::models::Models + '_ {
    fn check_task_flags<'a>(
        &'a self,
        source: Source,
        model: Option<&'a str>,
        effort: Option<&'a str>,
        permission: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), ApiError>> {
        Box::pin(async move {
            crate::routes::validate_flags(self.model_rule(), model, effort, permission).map_err(ApiError::bad_request)?;

            if let Some(effort) = effort.filter(|effort| !effort.is_empty()) {
                if let Some(accepted) = self.accepted_efforts(model).await {
                    if !accepted.iter().any(|known| known == effort) {
                        return Err(ApiError::bad_request(match accepted.is_empty() {
                            true => format!("{source} takes no effort for that model"),
                            false => format!("unknown {source} effort: {effort} (expected one of {})", accepted.join(", ")),
                        }));
                    }
                }
            }

            if let Some(permission) = permission.filter(|permission| !permission.is_empty()) {
                if !self.permission_is_known(permission) {
                    return Err(ApiError::bad_request(format!("unknown {source} permission mode: {permission}")));
                }
            }
            Ok(())
        })
    }
}

/// The expression, checked now, for the same reason.
pub(crate) fn validated_expr(expr: &str) -> Result<String, ApiError> {
    cron::parse(expr).map_err(ApiError::bad_request)?;
    Ok(expr.trim().to_string())
}

/// A supplied flag value, trimmed, with blank meaning "no value".
///
/// The one normalization every route goes through before anything else looks at
/// these, and it has to be first: `validate_flags` matches `model` against a
/// pattern that an empty string fails, so `{"model": ""}` would otherwise be a
/// confusing `400` on create while meaning "clear it" on update. Blank is the
/// only spelling a form has for "I do not want to set this", and it should mean
/// the same thing on every route.
pub(crate) fn flag(value: Option<&str>) -> Option<String> {
    value.map(str::trim).filter(|value| !value.is_empty()).map(str::to_owned)
}

/// An empty patch string clears the flag; an absent one leaves it alone.
pub(crate) fn patched_flag(current: &Nullable<String>, patch: Option<&str>) -> Nullable<String> {
    match patch {
        None => current.clone(),
        Some(value) => Nullable(flag(Some(value))),
    }
}

/// A store failure the client sees as a `500`.
pub(crate) fn write_failed(error: impl std::fmt::Display) -> ApiError {
    ApiError::internal(format!("failed to write scheduled tasks: {error}"))
}

/// What follows a write of `writer`'s, once it is stored: its audit entry, and
/// the notice to the person who is to approve the schedule, where this write is
/// what made it wait. `before` is the schedule as it was, if it was.
pub(crate) fn written(paths: &Arc<Paths>, writer: &Writer, before: Option<&Stored>, after: &Stored) {
    match before {
        Some(before) => audit::changed(paths, writer, before, after),
        None => audit::created(paths, writer, after),
    }
    if approval::is_waiting(after) && !before.is_some_and(approval::is_waiting) {
        phone::ask_to_approve(paths, after);
    }
}

/// A change that would bring back one schedule too many, which the client
/// sees as a `409`.
impl From<store::Refused> for ApiError {
    fn from(refused: store::Refused) -> Self {
        match refused {
            store::Refused::Full => ApiError::conflict(format!("at most {} schedules that are not completed or expired", store::MAX_SCHEDULES)),
        }
    }
}

/// Put a schedule's next run where it belongs for `now`: the next time of an
/// active one and none for any other, an expired end and an unreachable time
/// said rather than guessed at.
pub(crate) fn reschedule(stored: &mut Stored, now: SystemTime) {
    let now_ms = ms(now);
    let Some(trigger) = stored.trigger() else { return };
    if stored.status() != Some(ScheduleStatus::Active) {
        stored.row.next_run_ms = None;
        return;
    }
    let (jitter, expires) = stored
        .body
        .as_ref()
        .map_or((0, None), |body| (body.jitter_seconds, body.expires_at.clone()));
    let offset = match trigger {
        ScheduleTrigger::Cron(_) => timing::jitter_offset(stored.id(), jitter),
        ScheduleTrigger::At(_) => std::time::Duration::ZERO,
    };
    let next = match &trigger {
        ScheduleTrigger::Cron(_) => timing::next_after(&trigger, offset, now),
        ScheduleTrigger::At(at) => timing::moment(at),
    };
    let Some(next) = next else {
        stored.row.next_run_ms = None;
        let why = match &trigger {
            ScheduleTrigger::Cron(expr) => cron::parse(expr).err().unwrap_or_else(|| "the schedule never comes round".into()),
            ScheduleTrigger::At(_) => "the time is not an RFC 3339 time with an offset".into(),
        };
        let body = stored.body_mut();
        if body.problem.as_deref() != Some(why.as_str()) {
            body.problem = Some(why);
            body.problem_at = Some(iso8601(now));
        }
        return;
    };
    if let Some(end) = expires.as_deref().and_then(ms_of) {
        if ms(next) > end {
            stored.set_status(ScheduleStatus::Expired, now_ms);
            return;
        }
    }
    stored.row.next_run_ms = Some(ms(next));
}

/// Switch a schedule on or off. Switching a completed or expired one on starts
/// it over, its run count back at zero. Says whether that changed its state,
/// in which case it has to be rescheduled.
pub(crate) fn switch(stored: &mut Stored, enabled: bool, now_ms: i64) -> bool {
    let Some(status) = stored.status() else { return false };
    let next = match (status, enabled) {
        (ScheduleStatus::Active, false) => ScheduleStatus::Paused,
        (ScheduleStatus::Paused, true) => ScheduleStatus::Active,
        (ScheduleStatus::Completed | ScheduleStatus::Expired, true) => {
            stored.body_mut().run_count = 0;
            ScheduleStatus::Active
        }
        _ => return false,
    };
    stored.set_status(next, now_ms);
    true
}

/* ── the scheduled-task routes ───────────────────────────────────────── */

/// What the schedule routes and the runner use of the server's state.
#[derive(Clone)]
pub struct ScheduleState {
    /// The instance's paths, under which the schedules live.
    pub paths: Arc<Paths>,
    /// Accounts, injections and the spawn dependencies a fired schedule starts with.
    pub drive: Arc<crate::Drive>,
    /// The shared session-list feed, told when a fired schedule's session appears.
    pub global: Arc<crate::feed::global::GlobalFeed>,
    /// Cancelled by the shutdown supervisor; the runner stops on it.
    pub cancel: tokio_util::sync::CancellationToken,
}
droppen_http::substate!(ScheduleState);

/// Every task the scheduled-task routes can show: the schedules that are a
/// cron expression starting a session on one of their CLIs, oldest first.
pub async fn read_tasks(paths: &Paths) -> Vec<ScheduledTask> {
    legacy::tasks(&store::db(paths)).unwrap_or_else(|error| {
        tracing::error!(%error, "cannot read the schedules");
        Vec::new()
    })
}

/// Every scheduled task this instance runs.
#[api(id = "list_scheduled_tasks", group = "schedule", summary = "List scheduled tasks", responses(200 = "Every scheduled task this instance runs"))]
pub async fn list_scheduled_tasks(State(state): State<ScheduleState>) -> Json<ScheduledTaskList> {
    Json(ScheduledTaskList {
        tasks: read_tasks(state.paths.as_ref()).await,
    })
}

/// Create a scheduled task.
//
// The `400` is documented rather than left to `default` for a reason of this
// feature's own: the flag checks answer with the CLI's actual effort ladder —
// *"unknown claude effort: max (expected one of low, medium, high)"* — and that
// sentence is the entire payoff of checking at save time instead of at three in
// the morning. An undocumented status is typed away by `openapi-typescript`, so
// the form would be left with nothing to show but its own guess at what went
// wrong.
#[api(
    id = "create_scheduled_task",
    group = "schedule",
    summary = "Create a scheduled task",
    responses(200 = "Scheduled task created"),
    errors(
        400 = "Unusable schedule, working directory, prompt, or a flag value this CLI does not take",
        409 = "This instance already holds the maximum number of scheduled tasks"
    )
)]
pub async fn create_scheduled_task(
    State(state): State<ScheduleState>,
    #[api(skip)] caller: PrimaryCaller,
    ApiJson(body): ApiJson<ScheduledTaskCreate>,
) -> Result<Json<ScheduledTask>, ApiError> {
    let paths = state.paths.as_ref();
    let writer = Writer::of(&caller);
    let trigger = ScheduleTrigger::Cron(validated_expr(&body.expr)?);
    api::check_gap(&writer, &trigger)?;
    crate::routes::validate_text(&body.prompt).map_err(ApiError::bad_request)?;
    let (model, effort, permission) = (
        flag(body.model.as_deref()),
        flag(body.effort.as_deref()),
        flag(body.permission.as_deref()),
    );
    state
        .check_cli(body.source, model.as_deref(), effort.as_deref(), permission.as_deref())
        .await?;
    let cwd = validated_cwd(paths, &body.cwd).await?;

    let enabled = body.enabled.0.unwrap_or(true);
    let now = SystemTime::now();
    let stamp = iso8601(now);
    let mut stored_body = Body {
        overlap: Some(if body.skip_if_busy.0.unwrap_or(true) {
            ScheduleOverlap::Skip
        } else {
            ScheduleOverlap::Allow
        }),
        missed: Some(ScheduleMissed::Skip),
        // A task from these routes starts the way these tasks always have.
        legacy_start: true,
        created_at: stamp.clone(),
        updated_at: stamp,
        ..Body::default()
    };
    stored_body.set_trigger(&trigger);
    stored_body.set_action(&ScheduleAction::StartSession(StartSessionAction {
        model: Nullable(model),
        effort: Nullable(effort),
        permission: Nullable(permission),
        ..StartSessionAction::new(body.source, cwd, body.prompt)
    }));
    let status = if enabled { ScheduleStatus::Active } else { ScheduleStatus::Paused };
    let mut stored = Stored::new(new_id(), status, None, stored_body, ms(now));
    reschedule(&mut stored, now);
    Write::new(&writer, now, &state.drive.providers).created(&mut stored);

    let name = body.name.0;
    let db = store::db(paths);
    let id = stored.id().to_string();
    store::insert(&db, stored, |count| sanitize_name(name.as_deref(), &format!("task {}", count + 1)))
        .map_err(write_failed)?
        .map_err(|_| ApiError::conflict(format!("at most {} scheduled tasks", store::MAX_SCHEDULES)))
        .map(|stored| written(&state.paths, &writer, None, &stored))?;
    legacy::task(&db, &id)
        .map_err(write_failed)?
        .map(Json)
        .ok_or_else(|| ApiError::internal("the scheduled task was not stored"))
}

/// Check the prompt a patch gives a task, as its start will: as
/// `start_session` does, where it `starts_as_a_session`.
fn check_task_prompt(prompt: Option<&str>, starts_as_a_session: bool) -> Result<(), ApiError> {
    match prompt {
        Some(prompt) if starts_as_a_session => crate::agents::routes::start::checked_prompt("prompt", prompt).map(|_| ()),
        Some(prompt) => crate::routes::validate_text(prompt).map_err(ApiError::bad_request),
        None => Ok(()),
    }
}

/// The directory a patch gives a task, checked the same way.
async fn checked_task_cwd(paths: &Paths, cwd: Option<&str>, starts_as_a_session: bool) -> Result<Option<String>, ApiError> {
    Ok(match cwd {
        Some(cwd) if starts_as_a_session => Some(crate::agents::routes::start::checked_cwd(paths, cwd).await?),
        Some(cwd) => Some(validated_cwd(paths, cwd).await?),
        None => None,
    })
}

/// Change a scheduled task. Absent fields are left alone.
#[api(
    id = "update_scheduled_task",
    group = "schedule",
    summary = "Update a scheduled task",
    responses(200 = "Scheduled task updated"),
    errors(
        400 = "Unusable schedule, working directory, prompt, or a flag value this CLI does not take",
        404 = "Scheduled task not found",
        409 = "Switching a completed or expired schedule back on would go over the limit of unfinished schedules, or the task waits for approval and this would switch it on"
    )
)]
pub async fn update_scheduled_task(
    State(state): State<ScheduleState>,
    #[api(skip)] caller: PrimaryCaller,
    ApiPath(id): ApiPath<String>,
    ApiJson(body): ApiJson<ScheduledTaskUpdate>,
) -> Result<Json<ScheduledTask>, ApiError> {
    let paths = state.paths.as_ref();
    let db = store::db(paths);
    let expr = body.expr.as_deref().map(validated_expr).transpose()?;
    // These routes show a schedule from the schedule routes too, and that one
    // starts as `start_session` does: what they change of it is held to the
    // checks its start makes, or every run of it would fail.
    let starts_as_a_session = store::get(&db, &id)
        .map_err(write_failed)?
        .and_then(|stored| stored.body)
        .is_some_and(|stored| !stored.legacy_start);
    check_task_prompt(body.prompt.as_deref(), starts_as_a_session)?;
    // Read before the write, because what the flags have to be checked against
    // is the task *as it will be*: a patch that only switches `source` still has
    // to prove the effort and permission mode already stored are ones the other
    // CLI takes. The checks are async (codex's rungs come off the disk), so they
    // cannot run inside the transaction below; the values they vouch for are
    // re-derived there from whatever is current, and each of those is either
    // this patch's — just checked — or one that was checked when it was set.
    let stored = legacy::task(&db, &id)
        .map_err(write_failed)?
        .ok_or_else(|| ApiError::not_found("scheduled task not found"))?;
    let writer = Writer::of(&caller);
    if let Some(expr) = expr.as_ref().filter(|expr| **expr != stored.expr) {
        api::check_gap(&writer, &ScheduleTrigger::Cron(expr.clone()))?;
    }
    let source = body.source.0.unwrap_or(stored.source);
    state
        .check_cli(
            source,
            patched_flag(&stored.model, body.model.as_deref()).0.as_deref(),
            patched_flag(&stored.effort, body.effort.as_deref()).0.as_deref(),
            patched_flag(&stored.permission, body.permission.as_deref()).0.as_deref(),
        )
        .await?;
    let cwd = checked_task_cwd(paths, body.cwd.as_deref(), starts_as_a_session).await?;

    let now = SystemTime::now();
    let apply = |stored: &mut Stored, enabled: Option<bool>| {
        if !legacy::drawable(stored) {
            return Ok(None);
        }
        let Some(ScheduleTrigger::Cron(mut task_expr)) = stored.trigger() else {
            return Ok(None);
        };
        let Some(ScheduleAction::StartSession(mut action)) = stored.action() else {
            return Ok(None);
        };
        // Both of these move the next occurrence, and both must move it from
        // *now* rather than from whatever was stored: a task re-enabled at noon
        // whose stored time was this morning would otherwise fire the instant
        // the runner next looked, which is precisely the catch-up a task does
        // not do.
        let mut rescheduled = expr.is_some();
        if let Some(enabled) = enabled {
            rescheduled |= switch(stored, enabled, ms(now));
        }
        if let Some(expr) = expr {
            task_expr = expr;
            let stored_body = stored.body_mut();
            stored_body.problem = None;
            stored_body.problem_at = None;
        }
        // The login a schedule names is one CLI's; these routes have no field
        // to change it with, so they do not leave it to another.
        if action.source != source && !action.account.is_none() {
            return Err(ApiError::bad_request(
                "this schedule names an account of its CLI; change both with PATCH /api/schedules",
            ));
        }
        action.source = source;
        if let Some(cwd) = cwd {
            action.cwd = cwd;
        }
        if let Some(prompt) = body.prompt.0 {
            action.prompt = prompt;
        }
        action.model = patched_flag(&action.model, body.model.as_deref());
        action.effort = patched_flag(&action.effort, body.effort.as_deref());
        action.permission = patched_flag(&action.permission, body.permission.as_deref());
        let stored_body = stored.body_mut();
        if let Some(name) = body.name.as_deref() {
            stored_body.name = sanitize_name(Some(name), &stored_body.name);
        }
        if let Some(skip) = body.skip_if_busy.0 {
            stored_body.overlap = Some(if skip { ScheduleOverlap::Skip } else { ScheduleOverlap::Allow });
        }
        stored_body.set_trigger(&ScheduleTrigger::Cron(task_expr));
        stored_body.set_action(&ScheduleAction::StartSession(action));
        if rescheduled {
            reschedule(stored, now);
        }
        Ok::<_, ApiError>(Some(()))
    };
    let write = Write::new(&writer, now, &state.drive.providers);
    let updated = store::update(&db, &id, |stored| {
        // A task that waits is shown as switched off, and that is no request
        // to leave it off once it is approved.
        let enabled = body.enabled.0.filter(|enabled| *enabled || !approval::is_waiting(stored));
        write.change(stored, enabled == Some(true), |stored| apply(stored, enabled))
    })
    .map_err(write_failed)??;
    let (before, after) = updated.ok_or_else(|| ApiError::not_found("scheduled task not found"))?;
    written(&state.paths, &writer, Some(&before), &after);

    legacy::task(&db, &id)
        .map_err(write_failed)?
        .map(Json)
        .ok_or_else(|| ApiError::not_found("scheduled task not found"))
}

/// Delete a scheduled task. Sessions it already started are left alone.
#[api(
    id = "delete_scheduled_task",
    group = "schedule",
    summary = "Delete a scheduled task",
    responses(200 = "Scheduled task deleted"),
    errors(404 = "Scheduled task not found")
)]
pub async fn delete_scheduled_task(
    State(state): State<ScheduleState>,
    #[api(skip)] caller: PrimaryCaller,
    ApiPath(id): ApiPath<String>,
) -> Result<Json<SendResult>, ApiError> {
    let db = store::db(state.paths.as_ref());
    // Only a task these routes can show is one they can delete.
    legacy::task(&db, &id)
        .map_err(write_failed)?
        .ok_or_else(|| ApiError::not_found("scheduled task not found"))?;
    if !store::delete(&db, &id).map_err(write_failed)? {
        return Err(ApiError::not_found("scheduled task not found"));
    }
    audit::deleted(&state.paths, &Writer::of(&caller), &id);
    Ok(Json(SendResult { accepted: true }))
}

impl ScheduleState {
    /// Register this subsystem's routes.
    pub fn routes<S>(router: GotchaRouter<S>) -> GotchaRouter<S>
    where
        S: Clone + Send + Sync + 'static,
        ScheduleState: FromRef<S>,
    {
        router
            .get("/api/scheduled-tasks", list_scheduled_tasks)
            .post("/api/scheduled-tasks", create_scheduled_task)
            .patch("/api/scheduled-tasks/{id}", update_scheduled_task)
            .delete("/api/scheduled-tasks/{id}", delete_scheduled_task)
            .get("/api/schedules", api::list_schedules)
            .post("/api/schedules", api::create_schedule)
            .patch("/api/schedules/{id}", api::update_schedule)
            .delete("/api/schedules/{id}", api::delete_schedule)
            .get("/api/schedules/{id}/runs", api::list_schedule_runs)
            .post("/api/schedules/{id}/run", api::run_schedule)
            .post("/api/schedules/{id}/approve", api::approve_schedule)
            .get("/api/agents/schedules", agents::list_agent_schedules)
            .post("/api/agents/schedules", agents::create_agent_schedule)
            .patch("/api/agents/schedules/{id}", agents::update_agent_schedule)
            .delete("/api/agents/schedules/{id}", agents::delete_agent_schedule)
            .get("/api/agents/schedules/{id}/runs", agents::list_agent_schedule_runs)
            .post("/api/agents/schedules/{id}/run", agents::run_agent_schedule)
    }
}

#[cfg(test)]
mod tests;
