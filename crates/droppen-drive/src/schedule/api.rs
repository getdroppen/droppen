//! The schedule routes: `/api/schedules`.
//!
//! Everything a schedule can be — a one-shot, jitter, an end, a run limit,
//! what happens to a missed time — and its runs. Checked when it is written,
//! as the scheduled-task routes always were: a schedule that cannot run is
//! refused while someone is still looking at it, not discovered at three in
//! the morning.

use std::time::{Duration, SystemTime};

use gotcha::{api, Json, State};

use droppen_base::time::iso8601;
use droppen_http::error::ApiError;
use droppen_http::extract::{ApiJson, ApiPath, ApiQuery};
use droppen_http::openapi_ext::{Nullable, Optional};
use droppen_http::SendResult;
use droppen_instance::db::Db;

use super::approval::{self, Write, Writer};
use super::audit;
use super::model::{
    Body, Schedule, ScheduleAction, ScheduleApprove, ScheduleApproved, ScheduleCreate, ScheduleList, ScheduleMissed, ScheduleOverlap, ScheduleRun,
    ScheduleRunList, ScheduleRunStatus, ScheduleRunsQuery, ScheduleStatus, ScheduleTrigger, ScheduleUpdate,
};
use super::store::{self, ms, ms_of, Stored};
use crate::agents::AgentsCaller;
use crate::credential_settings::{PrimaryCaller, PrimaryWords};

use super::{
    flag, message, new_id, reschedule, runner, sanitize_name, switch, timing, validated_cwd, validated_expr, write_failed, written, ScheduleState,
};

/// What the refusals of the approve route say.
const APPROVE_WORDS: PrimaryWords = PrimaryWords {
    scoped: "a session cannot approve a schedule; a person does, signed in to Droppen",
    plugin: "a plugin cannot approve a schedule; a person does, in Droppen itself",
    primary: "approving a schedule takes a person's own login",
};
/// The least time between two runs of a recurring schedule a session sets up,
/// in minutes. A person may go down to one.
const SESSION_MIN_GAP: i64 = 5;
/// How many runs a page holds when the query does not say.
const DEFAULT_RUNS_PAGE: u32 = 20;
/// How many runs a page may hold.
const MAX_RUNS_PAGE: u32 = 100;
/// How far in the past a one-shot's moment may be when it is set: a client
/// that asks for "now" is a little late by the time the request lands.
const PAST_MOMENT_GRACE: Duration = Duration::from_secs(60);
/// The largest run limit a schedule may have.
const MAX_RUN_LIMIT: u32 = 1_000_000;

/// A trigger, checked: an expression that parses, or a moment with an offset
/// that has not gone by.
fn validated_trigger(trigger: &ScheduleTrigger, now: SystemTime) -> Result<ScheduleTrigger, ApiError> {
    match trigger {
        ScheduleTrigger::Cron(expr) => Ok(ScheduleTrigger::Cron(validated_expr(expr)?)),
        ScheduleTrigger::At(at) => {
            let moment = timing::moment(at).ok_or_else(|| ApiError::bad_request("`at` must be an RFC 3339 time with an offset"))?;
            if moment + PAST_MOMENT_GRACE < now {
                return Err(ApiError::bad_request("that time has already passed"));
            }
            Ok(ScheduleTrigger::At(iso8601(moment)))
        }
    }
}

/// Refuse a recurring schedule of a session or a plugin whose runs come too
/// close together.
pub(super) fn check_gap(writer: &Writer, trigger: &ScheduleTrigger) -> Result<(), ApiError> {
    let (Writer::Agent(_), ScheduleTrigger::Cron(expr)) = (writer, trigger) else {
        return Ok(());
    };
    let gap = super::cron::parse(expr).ok().as_ref().and_then(super::cron::shortest_gap);
    match gap.filter(|gap| *gap < SESSION_MIN_GAP) {
        Some(gap) => Err(ApiError::bad_request(format!(
            "a schedule a session or a plugin sets up leaves at least {SESSION_MIN_GAP} minutes between runs; this one has two {gap} apart"
        ))),
        None => Ok(()),
    }
}

/// Refuse a `reportTo` of a session or a plugin that is no session's ref: it
/// goes into the first message of every session the schedule starts, where free
/// text would be one more line of prompt. One that `was` there already is a
/// person's, and no reason to refuse a change of something else.
fn check_report_to(writer: &Writer, was: Option<&ScheduleAction>, action: &ScheduleAction) -> Result<(), ApiError> {
    let ScheduleAction::StartSession(start) = action else {
        return Ok(());
    };
    let same = matches!(was, Some(ScheduleAction::StartSession(was)) if was.report_to == start.report_to);
    let is_ref = |to: &str| {
        let id = AgentsCaller::parse(to).map(|session| session.id().to_string()).unwrap_or_default();
        !id.is_empty() && id.len() <= 128 && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    match (writer, start.report_to.0.as_deref()) {
        (Writer::Agent(_), Some(to)) if !same && !is_ref(to) => Err(ApiError::bad_request(
            "`reportTo` is a session ref, `<source>/<id>`; the schedule tools of a session also take `self`",
        )),
        _ => Ok(()),
    }
}

/// An end time, checked: a moment with an offset, normalised.
fn validated_end(expires_at: &str) -> Result<String, ApiError> {
    timing::moment(expires_at)
        .map(iso8601)
        .ok_or_else(|| ApiError::bad_request("`expiresAt` must be an RFC 3339 time with an offset"))
}

/// The rules that tie the fields together.
fn check_rules(trigger: &ScheduleTrigger, jitter_seconds: u32, expires_at: Option<&str>, max_runs: Option<u32>) -> Result<(), ApiError> {
    if jitter_seconds > timing::MAX_JITTER_SECONDS {
        return Err(ApiError::bad_request(format!(
            "`jitterSeconds` is at most {}",
            timing::MAX_JITTER_SECONDS
        )));
    }
    if max_runs.is_some_and(|max| max == 0 || max > MAX_RUN_LIMIT) {
        return Err(ApiError::bad_request(format!("`maxRuns` is between 1 and {MAX_RUN_LIMIT}")));
    }
    if matches!(trigger, ScheduleTrigger::At(_)) {
        if jitter_seconds > 0 {
            return Err(ApiError::bad_request(
                "a one-shot runs at the time it was given; it takes no `jitterSeconds`",
            ));
        }
        if expires_at.is_some() || max_runs.is_some() {
            return Err(ApiError::bad_request("a one-shot runs once; it takes no `expiresAt` or `maxRuns`"));
        }
    }
    Ok(())
}

/// An action, checked: a message with its session ([`message::checked`]), a
/// start against the CLI that will run it, with its directory resolved.
///
/// A task from the scheduled-task routes (`legacy_start`) is checked as those
/// routes check it, and takes none of the start options. Any other schedule
/// is checked as `start_session` checks a start, with the same words when it
/// is refused, and again when its time comes. Its effort and permission mode
/// are checked against its CLI here as well, which `start_session` does not
/// do: a mode the CLI does not have is refused now, not at every run.
async fn validated_action(state: &ScheduleState, action: ScheduleAction, legacy_start: bool) -> Result<ScheduleAction, ApiError> {
    let mut start = match action {
        ScheduleAction::StartSession(start) => start,
        ScheduleAction::SendMessage(action) => return message::checked(state, action).await.map(ScheduleAction::SendMessage),
    };
    start.model = Nullable(flag(start.model.0.as_deref()));
    start.effort = Nullable(flag(start.effort.0.as_deref()));
    start.permission = Nullable(flag(start.permission.0.as_deref()));
    if legacy_start {
        crate::routes::validate_text(&start.prompt).map_err(ApiError::bad_request)?;
        if start.uses_start_options() {
            return Err(ApiError::bad_request(
                "a task from the scheduled-task routes starts as those tasks do; it takes no acpAgent, account, title, reportTo, statusReceipts or afterRun",
            ));
        }
        state
            .check_cli(
                start.source,
                start.model.0.as_deref(),
                start.effort.0.as_deref(),
                start.permission.0.as_deref(),
            )
            .await?;
        start.cwd = validated_cwd(&state.paths, &start.cwd).await?;
        return Ok(ScheduleAction::StartSession(start));
    }
    // The title is checked as a run would have it and kept as it was given:
    // written out, `{date}` is longer than its name.
    let title = start
        .title
        .0
        .as_deref()
        .map(|title| super::launch::expand_title(title, SystemTime::now()));
    let checked = crate::agents::routes::start::validate(&state.drive, super::launch::ask(&start, title.as_deref())).await?;
    // What each CLI's flags mean, as the scheduled-task routes check them; an
    // ACP agent's are its own, and the shape check above is what it gets.
    if super::legacy::task_source(start.source) {
        state
            .check_cli(
                start.source,
                start.model.0.as_deref(),
                start.effort.0.as_deref(),
                start.permission.0.as_deref(),
            )
            .await?;
    }
    start.cwd = checked.cwd;
    start.acp_agent = Optional(checked.acp_agent);
    start.title = Optional(flag(start.title.0.as_deref()));
    start.report_to = Optional(checked.report_to);
    start.account = Optional(flag(start.account.0.as_deref()));
    Ok(ScheduleAction::StartSession(start))
}

/// The ref of the session to tell of failures, checked; none for a blank one.
async fn told_of_failures(state: &ScheduleState, session: Option<&str>) -> Result<Option<String>, ApiError> {
    match flag(session) {
        Some(session) => message::receiver(state, &session).await.map(Some),
        None => Ok(None),
    }
}

/// The refusal of a change made to a schedule that is no longer as it was read.
fn changed_meanwhile() -> ApiError {
    ApiError::conflict("this schedule was changed at the same moment; read it again and make the change again")
}

/// The wire shape of one stored schedule, read back.
fn read_back(state: &ScheduleState, id: &str) -> Result<Schedule, ApiError> {
    let db = store::db(&state.paths);
    db.schedules_read(|s| {
        let Some(row) = s.get(id)? else { return Ok(None) };
        store::wire(s, &Stored::from_row(row))
    })
    .map_err(write_failed)?
    .ok_or_else(|| ApiError::not_found("schedule not found"))
}

/// The refusal for changing or running a schedule this version does not know
/// all of, which says what it does not know.
fn unsupported(stored: &Stored) -> ApiError {
    ApiError::conflict(stored.unsupported().reason)
}

/// Every schedule of this instance.
#[api(id = "list_schedules", group = "schedule", summary = "List schedules", responses(200 = "Every schedule, oldest first, each with its newest run"))]
pub async fn list_schedules(State(state): State<ScheduleState>) -> Result<Json<ScheduleList>, ApiError> {
    store::list(&store::db(&state.paths)).map(Json).map_err(write_failed)
}

/// Create a schedule.
#[api(
    id = "create_schedule",
    group = "schedule",
    summary = "Create a schedule",
    responses(200 = "Schedule created"),
    errors(
        400 = "Unusable trigger, rule, working directory, prompt or message, or a flag value this CLI does not take",
        404 = "The session a message or a failure notice is to go to was not found",
        409 = "This instance already holds the maximum number of schedules that are not completed or expired, or the session a message or a failure notice is to go to is archived or cannot be sent one"
    )
)]
pub async fn create_schedule(
    State(state): State<ScheduleState>,
    #[api(skip)] caller: PrimaryCaller,
    ApiJson(body): ApiJson<ScheduleCreate>,
) -> Result<Json<Schedule>, ApiError> {
    create(&state, &Writer::of(&caller), body, None).await.map(|(schedule, _)| Json(schedule))
}

/// Create a schedule for `writer`, under `key` when a session gave one: a
/// second request under it gets the first one's schedule, as the answer's
/// second part says.
pub(crate) async fn create(state: &ScheduleState, writer: &Writer, body: ScheduleCreate, key: Option<&str>) -> Result<(Schedule, bool), ApiError> {
    let db = store::db(&state.paths);
    if let Some(key) = key {
        // Before the checks: a time that was ahead at the first try may be
        // past at the second.
        if let Some(made) = store::created_under(&db, writer.name(), key).map_err(write_failed)? {
            return read_back(state, made.id()).map(|schedule| (schedule, true));
        }
    }
    let now = SystemTime::now();
    let trigger = validated_trigger(&body.trigger, now)?;
    check_gap(writer, &trigger)?;
    let jitter = body.jitter_seconds.0.unwrap_or(0);
    let expires_at = flag(body.expires_at.as_deref()).map(|end| validated_end(&end)).transpose()?;
    if expires_at.as_deref().and_then(ms_of).is_some_and(|end| end <= ms(now)) {
        return Err(ApiError::bad_request("`expiresAt` has already passed"));
    }
    check_rules(&trigger, jitter, expires_at.as_deref(), body.max_runs.0)?;
    let action = validated_action(state, body.action, false).await?;
    check_report_to(writer, None, &action)?;
    let notify_on_failure = told_of_failures(state, body.notify_on_failure.as_deref()).await?;

    let missed = body.missed.0.unwrap_or(match trigger {
        ScheduleTrigger::Cron(_) => ScheduleMissed::Skip,
        ScheduleTrigger::At(_) => ScheduleMissed::RunOnce,
    });
    let stamp = iso8601(now);
    let mut stored_body = Body {
        jitter_seconds: jitter,
        overlap: Some(body.overlap.0.unwrap_or(ScheduleOverlap::Skip)),
        missed: Some(missed),
        expires_at,
        max_runs: body.max_runs.0,
        created_at: stamp.clone(),
        updated_at: stamp,
        ..Body::default()
    };
    stored_body.set_trigger(&trigger);
    stored_body.set_action(&action);
    message::settle(&mut stored_body, body.overlap.0)?;
    message::note_author(&mut stored_body, None, writer);
    stored_body.set_notify_on_failure(notify_on_failure.as_deref());
    if let Writer::Agent(who) = writer {
        stored_body.set_created_by(who, key);
    }
    let status = if body.enabled.0.unwrap_or(true) {
        ScheduleStatus::Active
    } else {
        ScheduleStatus::Paused
    };
    let mut stored = Stored::new(new_id(), status, None, stored_body, ms(now));
    reschedule(&mut stored, now);
    Write::new(writer, now, &state.drive.providers).created(&mut stored);

    let id = stored.id().to_string();
    let name = body.name.0;
    let stored = store::insert(&db, stored, |count| sanitize_name(name.as_deref(), &format!("schedule {}", count + 1)))
        .map_err(write_failed)?
        .map_err(|_| ApiError::conflict(format!("at most {} schedules that are not completed or expired", store::MAX_SCHEDULES)))?;
    let duplicate = stored.id() != id;
    if !duplicate {
        written(&state.paths, writer, None, &stored);
    }
    read_back(state, stored.id()).map(|schedule| (schedule, duplicate))
}

/// Change a schedule. Absent fields are left alone.
#[api(
    id = "update_schedule",
    group = "schedule",
    summary = "Update a schedule",
    responses(200 = "Schedule updated"),
    errors(
        400 = "Unusable trigger, rule, working directory, prompt or message, or a flag value this CLI does not take",
        404 = "Schedule not found, or the session a message or a failure notice is to go to",
        409 = "Switching a completed or expired schedule back on would go over the limit of unfinished schedules, the schedule waits for approval and this would switch it on, it uses something this version does not know, or the session a message or a failure notice is to go to is archived or cannot be sent one"
    )
)]
pub async fn update_schedule(
    State(state): State<ScheduleState>,
    #[api(skip)] caller: PrimaryCaller,
    ApiPath(id): ApiPath<String>,
    ApiJson(patch): ApiJson<ScheduleUpdate>,
) -> Result<Json<Schedule>, ApiError> {
    update(&state, &Writer::of(&caller), &id, patch, None).await.map(Json)
}

/// Change a schedule for `writer`. `read` is the action a new one was made
/// from; the change is refused when the schedule has another by then.
pub(crate) async fn update(
    state: &ScheduleState,
    writer: &Writer,
    id: &str,
    mut patch: ScheduleUpdate,
    read: Option<&serde_json::Value>,
) -> Result<Schedule, ApiError> {
    let db = store::db(&state.paths);
    let now = SystemTime::now();
    let current = known(&db, id)?;
    let current_body = current.body.clone().unwrap_or_default();

    let trigger = patch.trigger.0.as_ref().map(|trigger| validated_trigger(trigger, now)).transpose()?;
    if let Some(trigger) = &trigger {
        check_gap(writer, trigger)?;
    }
    let expires_at = match patch.expires_at.as_deref() {
        Some(end) => Some(flag(Some(end)).map(|end| validated_end(&end)).transpose()?),
        None => None,
    };
    if expires_at
        .as_ref()
        .and_then(|end| end.as_deref())
        .and_then(ms_of)
        .is_some_and(|end| end <= ms(now))
    {
        return Err(ApiError::bad_request("`expiresAt` has already passed"));
    }
    let max_runs = patch.max_runs.0.map(|max| (max > 0).then_some(max));
    let effective_trigger = trigger
        .clone()
        .or_else(|| current.trigger())
        .ok_or_else(|| ApiError::not_found("schedule not found"))?;
    check_rules(
        &effective_trigger,
        patch.jitter_seconds.0.unwrap_or(current_body.jitter_seconds),
        expires_at.clone().unwrap_or(current_body.expires_at.clone()).as_deref(),
        max_runs.unwrap_or(current_body.max_runs),
    )?;
    // A one-shot switched back on needs a time still ahead of it.
    if patch.enabled.0 == Some(true) && trigger.is_none() && current.status() != Some(ScheduleStatus::Active) {
        if let ScheduleTrigger::At(at) = &effective_trigger {
            if timing::moment(at).is_none_or(|moment| moment + PAST_MOMENT_GRACE < now) {
                return Err(ApiError::bad_request("that time has already passed; give the schedule a new one"));
            }
        }
    }
    let action = match patch.action.0.take() {
        Some(action) => Some(validated_action(state, action, current_body.legacy_start).await?),
        None => None,
    };
    let notify_on_failure = match patch.notify_on_failure.as_deref() {
        Some(session) => Some(told_of_failures(state, Some(session)).await?),
        None => None,
    };

    let change = Change {
        patch: &patch,
        writer,
        checked_as_a_task: current_body.legacy_start,
        trigger,
        action,
        expires_at,
        max_runs,
        notify_on_failure,
    };
    let write = Write::new(writer, now, &state.drive.providers);
    let updated = store::update(&db, id, |stored| {
        if read.is_some_and(|read| stored.body.as_ref().is_none_or(|body| body.action != *read)) {
            return Err(changed_meanwhile());
        }
        if let Some(action) = &change.action {
            check_report_to(writer, stored.action().as_ref(), action)?;
        }
        let switches_on = change.patch.enabled.0 == Some(true);
        write.change(stored, switches_on, |stored| apply_update(stored, &change, now))
    })
    .map_err(write_failed)??;
    let (before, after) = updated.ok_or_else(|| ApiError::not_found("schedule not found"))?;
    written(&state.paths, writer, Some(&before), &after);
    read_back(state, id)
}

/// Approve a schedule that a session made or changed to run with a permission
/// that is dangerous, or not known to be safe.
///
/// Only a person can, and only the schedule as they read it: `updatedAt` is
/// the one they saw, and a schedule that has changed since is refused.
#[api(
    id = "approve_schedule",
    group = "schedule",
    summary = "Approve a schedule",
    responses(200 = "Schedule approved"),
    errors(
        403 = "Not a person's own login",
        404 = "Schedule not found",
        409 = "The schedule changed since it was read, is not waiting for approval, or uses something this version does not know"
    )
)]
pub async fn approve_schedule(
    State(state): State<ScheduleState>,
    #[api(skip)] caller: PrimaryCaller,
    ApiPath(id): ApiPath<String>,
    ApiJson(body): ApiJson<ScheduleApprove>,
) -> Result<Json<ScheduleApproved>, ApiError> {
    caller.require_primary_for(&state.drive.auth, &APPROVE_WORDS)?;
    let db = store::db(&state.paths);
    known(&db, &id)?;
    let (run, approved) = store::update(&db, &id, |stored| {
        let run = approval::approve(stored, &body.updated_at, SystemTime::now())?;
        Ok::<_, ApiError>(Some((run, stored.clone())))
    })
    .map_err(write_failed)??
    .ok_or_else(|| ApiError::not_found("schedule not found"))?;
    audit::approved(&state.paths, &Writer::of(&caller), &approved);
    read_back(&state, &id).map(|schedule| Json(ScheduleApproved { schedule, run }))
}

/// A schedule this version knows all of, or the refusal for one it does not.
pub(crate) fn known(db: &Db, id: &str) -> Result<Stored, ApiError> {
    let stored = store::get(db, id)
        .map_err(write_failed)?
        .ok_or_else(|| ApiError::not_found("schedule not found"))?;
    match stored.is_known() {
        true => Ok(stored),
        false => Err(unsupported(&stored)),
    }
}

/// A patch whose fields have been checked, to go onto the schedule as it is
/// inside the write.
struct Change<'a> {
    /// The fields that need no checking.
    patch: &'a ScheduleUpdate,
    /// Who asks for it.
    writer: &'a Writer,
    /// Whether a new start was checked as one of the scheduled-task routes'
    /// tasks (`legacyStart`).
    checked_as_a_task: bool,
    /// A new trigger, checked.
    trigger: Option<ScheduleTrigger>,
    /// A new action, checked against its CLI.
    action: Option<ScheduleAction>,
    /// A new end, or `Some(None)` for none.
    expires_at: Option<Option<String>>,
    /// A new run limit, or `Some(None)` for none.
    max_runs: Option<Option<u32>>,
    /// Another session to tell of failures, checked, or `Some(None)` for none.
    notify_on_failure: Option<Option<String>>,
}

/// Put `change` onto `stored`, inside the write.
fn apply_update(stored: &mut Stored, change: &Change<'_>, now: SystemTime) -> Result<Option<()>, ApiError> {
    let (patch, now_ms) = (change.patch, ms(now));
    let mut rescheduled = false;
    let body = stored.body_mut();
    if let Some(name) = patch.name.as_deref() {
        body.name = sanitize_name(Some(name), &body.name);
    }
    if let Some(trigger) = &change.trigger {
        body.set_trigger(trigger);
        body.problem = None;
        body.problem_at = None;
        rescheduled = true;
    }
    if let Some(action) = &change.action {
        // Another change can have made it send a message meanwhile, which ends
        // its being such a task: its start is then held to other rules.
        if matches!(action, ScheduleAction::StartSession(_)) && body.legacy_start != change.checked_as_a_task {
            return Err(changed_meanwhile());
        }
        let before = body.action();
        body.set_action(action);
        message::note_author(body, before.as_ref(), change.writer);
    }
    if let Some(jitter) = patch.jitter_seconds.0 {
        rescheduled |= body.jitter_seconds != jitter;
        body.jitter_seconds = jitter;
    }
    if let Some(overlap) = patch.overlap.0 {
        body.overlap = Some(overlap);
    }
    message::settle(body, patch.overlap.0)?;
    if let Some(missed) = patch.missed.0 {
        body.missed = Some(missed);
    }
    if let Some(expires_at) = &change.expires_at {
        body.expires_at = expires_at.clone();
        rescheduled = true;
    }
    if let Some(max_runs) = change.max_runs {
        body.max_runs = max_runs;
        rescheduled = true;
    }
    if let Some(session) = &change.notify_on_failure {
        body.set_notify_on_failure(session.as_deref());
    }
    // Again, against the schedule as it now is: the check before the write saw
    // it as it was then, and two changes each allowed alone can together make
    // a one-shot with a jitter or an end.
    let rules = (body.jitter_seconds, body.expires_at.clone(), body.max_runs);
    let Some(trigger) = stored.trigger() else { return Ok(None) };
    check_rules(&trigger, rules.0, rules.1.as_deref(), rules.2)?;
    let finished = stored.status().is_some_and(ScheduleStatus::is_finished);
    match patch.enabled.0 {
        Some(enabled) => rescheduled |= switch(stored, enabled, now_ms),
        // A new time for a finished schedule is a new start.
        None if finished && change.trigger.is_some() => rescheduled |= switch(stored, true, now_ms),
        None => {}
    }
    if rescheduled {
        reschedule(stored, now);
        let body = stored.body_mut();
        let done = body.max_runs.is_some_and(|max| body.run_count >= max);
        if done && stored.status() == Some(ScheduleStatus::Active) {
            stored.set_status(ScheduleStatus::Completed, now_ms);
        }
    }
    Ok(Some(()))
}

/// Delete a schedule and its runs. Sessions it started are left alone.
#[api(
    id = "delete_schedule",
    group = "schedule",
    summary = "Delete a schedule",
    responses(200 = "Schedule deleted"),
    errors(404 = "Schedule not found")
)]
pub async fn delete_schedule(
    State(state): State<ScheduleState>,
    #[api(skip)] caller: PrimaryCaller,
    ApiPath(id): ApiPath<String>,
) -> Result<Json<SendResult>, ApiError> {
    delete(&state, &Writer::of(&caller), &id).map(Json)
}

/// Delete a schedule for `writer`, whether or not this version knows all of
/// it.
pub(crate) fn delete(state: &ScheduleState, writer: &Writer, id: &str) -> Result<SendResult, ApiError> {
    if !store::delete(&store::db(&state.paths), id).map_err(write_failed)? {
        return Err(ApiError::not_found("schedule not found"));
    }
    audit::deleted(&state.paths, writer, id);
    Ok(SendResult { accepted: true })
}

/// A schedule's runs, newest first.
#[api(
    id = "list_schedule_runs",
    group = "schedule",
    summary = "List a schedule's runs",
    responses(200 = "The schedule's runs, newest first"),
    errors(400 = "Unusable `before`", 404 = "Schedule not found")
)]
pub async fn list_schedule_runs(
    State(state): State<ScheduleState>,
    ApiPath(id): ApiPath<String>,
    ApiQuery(query): ApiQuery<ScheduleRunsQuery>,
) -> Result<Json<ScheduleRunList>, ApiError> {
    let db = store::db(&state.paths);
    store::get(&db, &id)
        .map_err(write_failed)?
        .ok_or_else(|| ApiError::not_found("schedule not found"))?;
    let before = match query.before.as_deref() {
        Some(before) => Some(ms_of(before).ok_or_else(|| ApiError::bad_request("`before` must be an RFC 3339 time"))?),
        None => None,
    };
    let limit = query.limit.unwrap_or(DEFAULT_RUNS_PAGE).clamp(1, MAX_RUNS_PAGE);
    let runs = store::runs(&db, &id, before, limit as usize).map_err(write_failed)?;
    Ok(Json(ScheduleRunList { runs }))
}

/// Run a schedule now.
///
/// Whatever its state, because a person asked: a paused or finished schedule
/// runs too. Its next time and its run count stay as they are, and a busy
/// previous session still skips the run when `overlap` is `skip`.
#[api(
    id = "run_schedule",
    group = "schedule",
    summary = "Run a schedule now",
    responses(200 = "The run, as recorded"),
    errors(
        404 = "Schedule not found",
        409 = "The schedule waits for approval, or uses something this version does not know"
    )
)]
pub async fn run_schedule(
    State(state): State<ScheduleState>,
    #[api(skip)] caller: PrimaryCaller,
    ApiPath(id): ApiPath<String>,
) -> Result<Json<ScheduleRun>, ApiError> {
    run(&state, &Writer::of(&caller), &id).await.map(Json)
}

/// Run a schedule now, for `writer`. A session's runs all count against the
/// hour's scheduled starts, also those of the scheduled-task routes' tasks,
/// which nothing else counts; a message counts for the session it goes to,
/// whoever runs it.
pub(crate) async fn run(state: &ScheduleState, writer: &Writer, id: &str) -> Result<ScheduleRun, ApiError> {
    let stored = known(&store::db(&state.paths), id)?;
    if approval::is_waiting(&stored) {
        return Err(approval::refusal(&stored));
    }
    let run = runner::run_now(state, &stored);
    let run = match (writer, stored.body.as_ref().is_some_and(|body| body.legacy_start)) {
        (Writer::Agent(_), true) => {
            let started = |run: &Option<ScheduleRun>| run.as_ref().is_some_and(|run| run.status == ScheduleRunStatus::Started);
            crate::agents::routes::start::counted(&state.drive, started, run).await?
        }
        _ => run.await,
    }
    .ok_or_else(|| ApiError::not_found("schedule not found"))?;
    audit::ran(&state.paths, writer, &run);
    Ok(run)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedule::model::StartSessionAction;
    use crate::schedule::testing::{self, schedule};
    use droppen_sessions::Source;

    /// A start on `source` in `cwd` with `prompt`, with what `change` sets.
    fn start_with(source: Source, cwd: &str, prompt: &str, change: impl FnOnce(&mut StartSessionAction)) -> StartSessionAction {
        let mut action = StartSessionAction::new(source, cwd.to_string(), prompt.to_string());
        change(&mut action);
        action
    }

    /// A schedule is refused with the very words `start_session` refuses the
    /// same start with: the routes share one check, and nothing of the
    /// schedule's own comes before it.
    #[tokio::test]
    async fn a_schedule_is_refused_in_the_words_start_session_uses() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = testing::state(dir.path());
        let cwd = dir.path().to_string_lossy().into_owned();
        let long = "x".repeat(201);
        let gone = dir.path().join("gone").to_string_lossy().into_owned();
        let chats = droppen_sessions::chats_cwd(&state.paths);
        std::fs::create_dir_all(&chats).expect("the chats directory");
        let chats = chats.to_string_lossy().into_owned();
        let cases: Vec<(&str, StartSessionAction)> = vec![
            ("an empty prompt", start_with(Source::Claude, &cwd, "", |_| {})),
            ("a blank prompt", start_with(Source::Claude, &cwd, "   ", |_| {})),
            (
                "a long title",
                start_with(Source::Claude, &cwd, "go", |a| a.title = Optional(Some(long.clone()))),
            ),
            (
                "an agent on a CLI",
                start_with(Source::Claude, &cwd, "go", |a| a.acp_agent = Optional(Some("x".into()))),
            ),
            (
                "a flag that reads as one",
                start_with(Source::Claude, &cwd, "go", |a| a.model = Nullable(Some("--x".into()))),
            ),
            (
                "an unknown login",
                start_with(Source::Claude, &cwd, "go", |a| a.account = Optional(Some("nobody".into()))),
            ),
            ("no directory", start_with(Source::Claude, " ", "go", |_| {})),
            ("a directory that is gone", start_with(Source::Claude, &gone, "go", |_| {})),
            ("the instant chats' directory", start_with(Source::Claude, &chats, "go", |_| {})),
            (
                "a long reportTo",
                start_with(Source::Claude, &cwd, "go", |a| a.report_to = Optional(Some(long.clone()))),
            ),
        ];
        for (case, action) in cases {
            let ours = validated_action(&state, ScheduleAction::StartSession(action.clone()), false)
                .await
                .expect_err(case);
            let theirs =
                match crate::agents::routes::start::validate(&state.drive, crate::schedule::launch::ask(&action, action.title.0.as_deref())).await {
                    Err(refusal) => refusal,
                    Ok(_) => panic!("{case}: start_session takes it"),
                };
            assert_eq!(ours.status(), theirs.status(), "{case}");
            assert_eq!(ours.body(), theirs.body(), "{case}");
        }
    }

    /// A title is as long as its runs will have it, `{date}` and `{time}`
    /// written out, and is kept as it was given.
    #[tokio::test]
    async fn a_title_is_measured_as_its_runs_will_have_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = testing::state(dir.path());
        let cwd = dir.path().to_string_lossy().into_owned();
        let titled = |title: String| start_with(Source::Claude, &cwd, "go", |a| a.title = Optional(Some(title)));
        // 200 characters as given, 204 with the date written out.
        let action = titled(format!("{}{{date}}", "x".repeat(194)));
        let refused = validated_action(&state, ScheduleAction::StartSession(action), false)
            .await
            .expect_err("too long for a run");
        assert!(
            refused.body().to_string().contains("title exceeds the 200 character limit"),
            "{}",
            refused.body()
        );
        // 200 characters written out, whatever the names' own length.
        for title in [format!("{}{{date}}", "x".repeat(190)), format!("{}{{time}}", "x".repeat(195))] {
            let kept = validated_action(&state, ScheduleAction::StartSession(titled(title.clone())), false)
                .await
                .expect("a run can have it");
            let ScheduleAction::StartSession(kept) = kept else { panic!("a start") };
            assert_eq!(kept.title.0, Some(title), "kept as it was given");
        }
    }

    /// A task from the scheduled-task routes takes none of the start options,
    /// and runs on Claude Code or Codex only; any other schedule is stored
    /// with its options as the check left them.
    #[tokio::test]
    async fn a_task_takes_no_start_options_and_a_schedule_keeps_them_checked() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = testing::state(dir.path());
        let cwd = dir.path().to_string_lossy().into_owned();
        let options: [(&str, fn(&mut StartSessionAction)); 6] = [
            ("acpAgent", |a| a.acp_agent = Optional(Some("x".into()))),
            ("account", |a| a.account = Optional(Some("local".into()))),
            ("title", |a| a.title = Optional(Some("t".into()))),
            ("reportTo", |a| a.report_to = Optional(Some("claude/boss".into()))),
            ("statusReceipts", |a| a.status_receipts = Optional(Some(false))),
            ("afterRun", |a| {
                a.after_run = Optional(Some(crate::schedule::model::ScheduleAfterRun::Archive))
            }),
        ];
        for (option, set) in options {
            let action = start_with(Source::Claude, &cwd, "go", set);
            let refused = validated_action(&state, ScheduleAction::StartSession(action), true)
                .await
                .expect_err(option);
            assert_eq!(refused.status().as_u16(), 400, "{option}");
            assert!(refused.body().to_string().contains("takes no acpAgent"), "{option}: {}", refused.body());
        }
        let acp = validated_action(&state, ScheduleAction::StartSession(start_with(Source::Acp, &cwd, "go", |_| {})), true)
            .await
            .expect_err("a task on an ACP agent");
        assert!(acp.body().to_string().contains("Claude Code or Codex"), "{}", acp.body());

        let kept = validated_action(
            &state,
            ScheduleAction::StartSession(start_with(Source::Claude, &format!(" {cwd} "), "go", |a| {
                a.title = Optional(Some("  nightly  ".into()));
                a.report_to = Optional(Some(" claude/boss ".into()));
                a.account = Optional(Some("local".into()));
            })),
            false,
        )
        .await
        .expect("a schedule takes them");
        let ScheduleAction::StartSession(kept) = kept else { panic!("a start") };
        assert_eq!(kept.title.0.as_deref(), Some("nightly"));
        assert_eq!(kept.report_to.0.as_deref(), Some("claude/boss"));
        assert_eq!(kept.account.0.as_deref(), Some("local"));
        assert!(!kept.cwd.starts_with(' ') && !kept.cwd.ends_with(' '), "{}", kept.cwd);
    }

    /// Two changes each allowed against the schedule they were checked on
    /// can still meet in the write: a one-shot from one and a jitter from the
    /// other is refused there, and so is a start that was checked as a task of
    /// the scheduled-task routes, on what has become no such task.
    #[test]
    fn a_change_is_checked_again_against_the_schedule_as_it_is() {
        let now = SystemTime::now();
        let writer = Writer::Agent("claude/boss".into());
        let at = ScheduleTrigger::At(iso8601(now + Duration::from_secs(3600)));
        // As the other change left it: no longer recurring.
        let mut stored = schedule("s", at, testing::start("/w", "go"), ScheduleStatus::Active);
        let patch = ScheduleUpdate {
            jitter_seconds: droppen_http::openapi_ext::Optional(Some(60)),
            ..ScheduleUpdate::default()
        };
        let mut change = Change {
            patch: &patch,
            writer: &writer,
            checked_as_a_task: false,
            trigger: None,
            action: None,
            expires_at: None,
            max_runs: None,
            notify_on_failure: None,
        };
        let refused = apply_update(&mut stored, &change, now).expect_err("a one-shot takes no jitter");
        assert_eq!(refused.status().as_u16(), 400);

        let mut stored = schedule(
            "s",
            ScheduleTrigger::Cron("0 9 * * *".into()),
            testing::start("/w", "go"),
            ScheduleStatus::Active,
        );
        let unchanged = ScheduleUpdate::default();
        change.patch = &unchanged;
        change.action = Some(testing::start("/w", "other"));
        for (task, checked_as_a_task) in [(false, true), (true, false)] {
            stored.body_mut().legacy_start = task;
            change.checked_as_a_task = checked_as_a_task;
            let refused = apply_update(&mut stored, &change, now).expect_err("checked as something else");
            assert_eq!(refused.status().as_u16(), 409);
            change.checked_as_a_task = task;
            assert!(apply_update(&mut stored, &change, now).expect("checked as what it is").is_some());
        }
    }
}
