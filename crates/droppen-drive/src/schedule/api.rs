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
use droppen_http::openapi_ext::Nullable;
use droppen_http::SendResult;

use super::model::{
    Body, Schedule, ScheduleAction, ScheduleCreate, ScheduleList, ScheduleMissed, ScheduleOverlap, ScheduleRun, ScheduleRunList, ScheduleRunsQuery,
    ScheduleStatus, ScheduleTrigger, ScheduleUpdate,
};
use super::store::{self, ms, ms_of, Stored};
use super::{flag, new_id, reschedule, runner, sanitize_name, switch, timing, validated_cwd, validated_expr, write_failed, ScheduleState};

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

/// An action, checked against the CLI that will run it, with its directory
/// resolved.
async fn validated_action(state: &ScheduleState, action: ScheduleAction) -> Result<ScheduleAction, ApiError> {
    let ScheduleAction::StartSession(mut start) = action;
    crate::routes::validate_text(&start.prompt).map_err(ApiError::bad_request)?;
    start.model = Nullable(flag(start.model.0.as_deref()));
    start.effort = Nullable(flag(start.effort.0.as_deref()));
    start.permission = Nullable(flag(start.permission.0.as_deref()));
    state
        .check_cli(
            start.source,
            start.model.0.as_deref(),
            start.effort.0.as_deref(),
            start.permission.0.as_deref(),
        )
        .await?;
    start.cwd = validated_cwd(&state.paths, &start.cwd).await?;
    Ok(ScheduleAction::StartSession(start))
}

/// The wire shape of one stored schedule, read back.
fn read_back(state: &ScheduleState, id: &str) -> Result<Json<Schedule>, ApiError> {
    let db = store::db(&state.paths);
    db.schedules_read(|s| {
        let Some(row) = s.get(id)? else { return Ok(None) };
        store::wire(s, &Stored::from_row(row))
    })
    .map_err(write_failed)?
    .map(Json)
    .ok_or_else(|| ApiError::not_found("schedule not found"))
}

/// Every schedule this instance runs.
#[api(id = "list_schedules", group = "schedule", summary = "List schedules", responses(200 = "Every schedule, oldest first, each with its newest run"))]
pub async fn list_schedules(State(state): State<ScheduleState>) -> Result<Json<ScheduleList>, ApiError> {
    let schedules = store::list(&store::db(&state.paths)).map_err(write_failed)?;
    Ok(Json(ScheduleList {
        total: schedules.len(),
        schedules,
    }))
}

/// Create a schedule.
#[api(
    id = "create_schedule",
    group = "schedule",
    summary = "Create a schedule",
    responses(200 = "Schedule created"),
    errors(
        400 = "Unusable trigger, rule, working directory, prompt, or a flag value this CLI does not take",
        409 = "This instance already holds the maximum number of schedules that are not completed or expired"
    )
)]
pub async fn create_schedule(State(state): State<ScheduleState>, ApiJson(body): ApiJson<ScheduleCreate>) -> Result<Json<Schedule>, ApiError> {
    let now = SystemTime::now();
    let trigger = validated_trigger(&body.trigger, now)?;
    let jitter = body.jitter_seconds.0.unwrap_or(0);
    let expires_at = flag(body.expires_at.as_deref()).map(|end| validated_end(&end)).transpose()?;
    if expires_at.as_deref().and_then(ms_of).is_some_and(|end| end <= ms(now)) {
        return Err(ApiError::bad_request("`expiresAt` has already passed"));
    }
    check_rules(&trigger, jitter, expires_at.as_deref(), body.max_runs.0)?;
    let action = validated_action(&state, body.action).await?;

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
    let status = if body.enabled.0.unwrap_or(true) {
        ScheduleStatus::Active
    } else {
        ScheduleStatus::Paused
    };
    let mut stored = Stored::new(new_id(), status, None, stored_body, ms(now));
    reschedule(&mut stored, now);

    let name = body.name.0;
    let stored = store::insert(&store::db(&state.paths), stored, |count| {
        sanitize_name(name.as_deref(), &format!("schedule {}", count + 1))
    })
    .map_err(write_failed)?
    .map_err(|_| ApiError::conflict(format!("at most {} schedules that are not completed or expired", store::MAX_SCHEDULES)))?;
    stored
        .to_wire(None)
        .map(Json)
        .ok_or_else(|| ApiError::internal("the schedule was not stored"))
}

/// Change a schedule. Absent fields are left alone.
#[api(
    id = "update_schedule",
    group = "schedule",
    summary = "Update a schedule",
    responses(200 = "Schedule updated"),
    errors(
        400 = "Unusable trigger, rule, working directory, prompt, or a flag value this CLI does not take",
        404 = "Schedule not found",
        409 = "Switching a completed or expired schedule back on would go over the limit of unfinished schedules"
    )
)]
pub async fn update_schedule(
    State(state): State<ScheduleState>,
    ApiPath(id): ApiPath<String>,
    ApiJson(mut patch): ApiJson<ScheduleUpdate>,
) -> Result<Json<Schedule>, ApiError> {
    let db = store::db(&state.paths);
    let now = SystemTime::now();
    let current = store::get(&db, &id)
        .map_err(write_failed)?
        .filter(Stored::is_known)
        .ok_or_else(|| ApiError::not_found("schedule not found"))?;
    let current_body = current.body.clone().unwrap_or_default();

    let trigger = patch.trigger.0.as_ref().map(|trigger| validated_trigger(trigger, now)).transpose()?;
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
        Some(action) => Some(validated_action(&state, action).await?),
        None => None,
    };

    let change = Change {
        patch: &patch,
        trigger,
        action,
        expires_at,
        max_runs,
    };
    let updated = store::update(&db, &id, |stored| apply_update(stored, &change, now)).map_err(write_failed)??;
    updated.ok_or_else(|| ApiError::not_found("schedule not found"))?;
    read_back(&state, &id)
}

/// A patch whose fields have been checked, to go onto the schedule as it is
/// inside the write.
struct Change<'a> {
    /// The fields that need no checking.
    patch: &'a ScheduleUpdate,
    /// A new trigger, checked.
    trigger: Option<ScheduleTrigger>,
    /// A new action, checked against its CLI.
    action: Option<ScheduleAction>,
    /// A new end, or `Some(None)` for none.
    expires_at: Option<Option<String>>,
    /// A new run limit, or `Some(None)` for none.
    max_runs: Option<Option<u32>>,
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
        body.set_action(action);
    }
    if let Some(jitter) = patch.jitter_seconds.0 {
        rescheduled |= body.jitter_seconds != jitter;
        body.jitter_seconds = jitter;
    }
    if let Some(overlap) = patch.overlap.0 {
        body.overlap = Some(overlap);
    }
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
    body.updated_at = iso8601(now);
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
pub async fn delete_schedule(State(state): State<ScheduleState>, ApiPath(id): ApiPath<String>) -> Result<Json<SendResult>, ApiError> {
    if !store::delete(&store::db(&state.paths), &id).map_err(write_failed)? {
        return Err(ApiError::not_found("schedule not found"));
    }
    Ok(Json(SendResult { accepted: true }))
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
    errors(404 = "Schedule not found")
)]
pub async fn run_schedule(State(state): State<ScheduleState>, ApiPath(id): ApiPath<String>) -> Result<Json<ScheduleRun>, ApiError> {
    let stored = store::get(&store::db(&state.paths), &id)
        .map_err(write_failed)?
        .filter(Stored::is_known)
        .ok_or_else(|| ApiError::not_found("schedule not found"))?;
    runner::run_now(&state, &stored)
        .await
        .map(Json)
        .ok_or_else(|| ApiError::not_found("schedule not found"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedule::testing::{self, schedule};

    /// Two changes each allowed against the schedule they were checked on
    /// can still meet in the write: a one-shot from one and a jitter from the
    /// other is refused there.
    #[test]
    fn a_change_is_checked_again_against_the_schedule_as_it_is() {
        let now = SystemTime::now();
        let at = ScheduleTrigger::At(iso8601(now + Duration::from_secs(3600)));
        // As the other change left it: no longer recurring.
        let mut stored = schedule("s", at, testing::start("/w", "go"), ScheduleStatus::Active);
        let patch = ScheduleUpdate {
            jitter_seconds: droppen_http::openapi_ext::Optional(Some(60)),
            ..ScheduleUpdate::default()
        };
        let change = Change {
            patch: &patch,
            trigger: None,
            action: None,
            expires_at: None,
            max_runs: None,
        };
        let refused = apply_update(&mut stored, &change, now).expect_err("a one-shot takes no jitter");
        assert_eq!(refused.status().as_u16(), 400);
    }
}
