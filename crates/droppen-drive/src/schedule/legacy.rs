//! The scheduled tasks of the routes before schedules, and the binary before
//! this one.
//!
//! # What an older binary sees
//!
//! A binary from before the schedule tables reads `scheduled_tasks` — one JSON
//! payload per task, read field by field ([`task_at`]) and rewritten whole on
//! every save — and runs what it finds. A demotion to one (`droppen-server`'s
//! supervisor steps down after three fast failures) must neither lose the
//! schedules nor bring back ones a person removed, so that table is kept as
//! the older binary's *view*: [`mirror`] writes, in the same transaction as
//! the schedule, the row of every schedule that binary can run exactly as
//! this one would ([`exact`]), and removes the row of one it no longer can.
//! A schedule it cannot run — a one-shot, a jittered or expiring one, one
//! made by the new routes — is simply not there for it: it does not fire
//! during the demotion, and is still here afterwards.
//!
//! # Coming back
//!
//! [`reconcile`] runs when the runner starts, inside the instance lock. It
//! imports every task row this store does not have yet — the whole list, the
//! first time this binary starts, and afterwards anything an older binary
//! created — and takes back what an older binary did to a mirrored one:
//! an edit (its `updatedAt` moved), a run (its `lastRunAt` moved) or a
//! removal (the row is gone, and only that binary removes a mirrored row
//! without clearing `mirrored` in the same transaction). A schedule this
//! binary does not know all of ([`super::compat`]) it leaves as it is, even
//! where its row is gone. It never changes the task rows on its own account,
//! so a failure costs nothing but a retry.

use std::collections::HashSet;
use std::time::SystemTime;

use serde_json::Value;

use droppen_http::openapi_ext::Nullable;
use droppen_instance::db::{Db, LegacyRow, Schedules, StoreResult};
use droppen_sessions::attention::seen::key_of;
use droppen_sessions::Source;

use super::model::{
    Body, ScheduleAction, ScheduleMissed, ScheduleOverlap, ScheduleRunStatus, ScheduleRunTrigger, ScheduleStatus, ScheduleTrigger, StartSessionAction,
};
use super::store::{self, iso_ms, ms, ms_of, NewRun, Run, Stored};
use super::{new_id, now_iso, sanitize_name, ScheduledTask, TaskStatus};

/* ── reading a task row ──────────────────────────────────────────────── */

/// A string field, or the empty string, from a hand-editable row.
fn string_at(entry: &Value, key: &str) -> String {
    entry.get(key).and_then(Value::as_str).unwrap_or_default().to_string()
}

/// An optional string field: absent, `null` and the wrong type all read as none.
fn optional_at(entry: &Value, key: &str) -> Nullable<String> {
    Nullable(
        entry
            .get(key)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned),
    )
}

/// One task, rebuilt field by field from whatever the row held.
///
/// Per-field coercion rather than one `serde_json::from_str`, for the reason
/// [`droppen_notify::notify::store::read`] gives: a row that has been damaged —
/// by an older build, or by hand — with a number where a string belongs should
/// cost that field and not the whole list. It is the reader the binary before
/// this one has, so what it makes of a row is what that binary would run.
pub(super) fn task_at(entry: &Value, index: usize) -> ScheduledTask {
    ScheduledTask {
        id: entry
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map_or_else(new_id, str::to_owned),
        name: sanitize_name(entry.get("name").and_then(Value::as_str), &format!("task {}", index + 1)),
        // A task whose `enabled` went missing is off: the failure mode of
        // guessing wrong in the other direction is a CLI nobody asked for.
        enabled: entry.get("enabled").and_then(Value::as_bool).unwrap_or(false),
        source: source_at(entry.get("source").and_then(Value::as_str)),
        expr: string_at(entry, "expr"),
        cwd: string_at(entry, "cwd"),
        prompt: string_at(entry, "prompt"),
        model: optional_at(entry, "model"),
        effort: optional_at(entry, "effort"),
        permission: optional_at(entry, "permission"),
        skip_if_busy: entry.get("skipIfBusy").and_then(Value::as_bool).unwrap_or(true),
        created_at: entry.get("createdAt").and_then(Value::as_str).map_or_else(now_iso, str::to_owned),
        updated_at: entry.get("updatedAt").and_then(Value::as_str).map_or_else(now_iso, str::to_owned),
        next_run_at: optional_at(entry, "nextRunAt"),
        last_run_at: optional_at(entry, "lastRunAt"),
        last_status: Nullable(
            entry
                .get("lastStatus")
                .and_then(|value| serde_json::from_value::<TaskStatus>(value.clone()).ok()),
        ),
        last_error: optional_at(entry, "lastError"),
        last_session_id: optional_at(entry, "lastSessionId"),
    }
}

/// Every task row, each as its older binary reads it, keyed by the row's own
/// id. A payload that is not JSON at all reads as nothing, as it always did,
/// and keeps its row.
fn read_rows(s: &Schedules<'_>) -> StoreResult<Vec<(String, Option<ScheduledTask>)>> {
    Ok(s.legacy_rows()?
        .into_iter()
        .enumerate()
        .map(|(index, row)| {
            let task = serde_json::from_str::<Value>(&row.payload).ok().map(|entry| {
                let mut task = task_at(&entry, index);
                task.id = row.id.clone();
                task
            });
            (row.id, task)
        })
        .collect())
}

/* ── what the old routes and an older binary see ─────────────────────── */

/// The CLI a row names. Claude when the row does not say, which is what a row
/// written before this field existed means. A stored "acp" or an unknown name
/// reads as Claude too, as it always has.
fn source_at(name: Option<&str>) -> Source {
    match name {
        Some("codex") => Source::Codex,
        Some("agy") => Source::Agy,
        _ => Source::Claude,
    }
}

/// The CLIs a scheduled task could run on: the ones the reader above, which
/// is an older binary's too, reads back as themselves. Any other would run
/// there as Claude.
pub(crate) fn task_source(source: Source) -> bool {
    source_at(Some(source.as_str())) == source
}

/// Whether the old routes can show a schedule: a cron expression starting a
/// session on one of their CLIs.
pub(crate) fn drawable(stored: &Stored) -> bool {
    stored.status().is_some()
        && matches!(stored.trigger(), Some(ScheduleTrigger::Cron(_)))
        && matches!(stored.action(), Some(ScheduleAction::StartSession(action)) if task_source(action.source))
}

/// Whether an older binary would run a schedule exactly as this one does: a
/// task as those routes made it, with nothing set they never had. One that
/// waits for approval is neither active nor paused.
pub(crate) fn exact(stored: &Stored) -> bool {
    let Some(body) = stored.body.as_ref() else { return false };
    drawable(stored)
        && body.legacy_start
        && matches!(stored.status(), Some(ScheduleStatus::Active | ScheduleStatus::Paused))
        && body.jitter_seconds == 0
        && body.expires_at.is_none()
        && body.max_runs.is_none()
        && body.missed() == ScheduleMissed::Skip
        && matches!(stored.action(), Some(ScheduleAction::StartSession(action)) if !action.uses_start_options())
}

/// What a run's status was called on a task.
fn task_status(status: ScheduleRunStatus) -> TaskStatus {
    match status {
        ScheduleRunStatus::Started | ScheduleRunStatus::Delivered | ScheduleRunStatus::Queued => TaskStatus::Ok,
        ScheduleRunStatus::SkippedBusy => TaskStatus::SkippedBusy,
        ScheduleRunStatus::SkippedMissed => TaskStatus::SkippedMissed,
        ScheduleRunStatus::Failed => TaskStatus::Failed,
    }
}

/// A drawable schedule as a task: `newest` is its newest run, `started` its
/// newest that started a session.
pub(crate) fn project(stored: &Stored, newest: Option<&Run>, started: Option<&Run>) -> Option<ScheduledTask> {
    if !drawable(stored) {
        return None;
    }
    let body = stored.body.as_ref()?;
    let Some(ScheduleTrigger::Cron(expr)) = body.trigger() else {
        return None;
    };
    let Some(ScheduleAction::StartSession(action)) = body.action() else {
        return None;
    };
    let status = stored.status()?;
    let newest_status = newest.and_then(Run::status);
    let mut task = ScheduledTask {
        id: stored.id().to_string(),
        name: body.name.clone(),
        enabled: status == ScheduleStatus::Active,
        source: action.source,
        expr,
        cwd: action.cwd,
        prompt: action.prompt,
        model: action.model,
        effort: action.effort,
        permission: action.permission,
        skip_if_busy: body.overlap() == ScheduleOverlap::Skip,
        created_at: body.created_at.clone(),
        updated_at: body.updated_at.clone(),
        next_run_at: Nullable(stored.row.next_run_ms.map(iso_ms)),
        last_run_at: Nullable(newest.map(|run| iso_ms(run.row.fired_ms))),
        last_status: Nullable(newest_status.map(task_status)),
        last_error: Nullable(
            newest
                .filter(|_| newest_status == Some(ScheduleRunStatus::Failed))
                .and_then(|run| run.body().error.clone()),
        ),
        last_session_id: Nullable(
            started
                .and_then(|run| run.row.session_ref.as_deref())
                .and_then(|session| session.split_once('/'))
                .map(|(_, id)| id.to_string()),
        ),
    };
    // An expression that stopped parsing is said once, as a task status, for
    // as long as nothing newer happened.
    if let (Some(problem), Some(at)) = (&body.problem, body.problem_at.as_deref().and_then(ms_of)) {
        if newest.is_none_or(|run| at >= run.row.fired_ms) {
            task.last_run_at = Nullable(Some(iso_ms(at)));
            task.last_status = Nullable(Some(TaskStatus::InvalidExpression));
            task.last_error = Nullable(Some(problem.clone()));
        }
    }
    Some(task)
}

/// A drawable schedule as a task, with its runs read in `s`.
pub(crate) fn task_in(s: &Schedules<'_>, stored: &Stored) -> StoreResult<Option<ScheduledTask>> {
    if !drawable(stored) {
        return Ok(None);
    }
    let newest = store::newest_run(s, stored.id())?;
    let started = store::newest_started(s, stored.id())?;
    Ok(project(stored, newest.as_ref(), started.as_ref()))
}

/// Every schedule the old routes can show, as tasks, oldest first.
pub(crate) fn tasks(db: &Db) -> StoreResult<Vec<ScheduledTask>> {
    db.schedules_read(|s| {
        let mut out = Vec::new();
        for row in s.all()? {
            let stored = Stored::from_row(row);
            if stored.is_known() {
                out.extend(task_in(s, &stored)?);
            }
        }
        Ok(out)
    })
}

/// One schedule the old routes can show, as a task.
pub(crate) fn task(db: &Db, id: &str) -> StoreResult<Option<ScheduledTask>> {
    db.schedules_read(|s| {
        let Some(row) = s.get(id)? else { return Ok(None) };
        let stored = Stored::from_row(row);
        if !stored.is_known() {
            return Ok(None);
        }
        task_in(s, &stored)
    })
}

/// Keep the older binary's row for `stored` in step with it, in the
/// transaction `s` is: written when [`exact`], removed when it was there and
/// no longer is. Sets `mirrored` to say which.
pub(crate) fn mirror(s: &Schedules<'_>, stored: &mut Stored) -> StoreResult<()> {
    let id = stored.id().to_string();
    let projected = if exact(stored) { task_in(s, stored)? } else { None };
    let body = stored.body_mut();
    match projected {
        Some(task) => {
            let payload = serde_json::to_string(&task).unwrap_or_else(|_| "{}".to_string());
            s.put_legacy(&LegacyRow { id, payload })?;
            body.mirrored = true;
        }
        None => {
            if body.mirrored {
                s.delete_legacy(&id)?;
            }
            body.mirrored = false;
        }
    }
    Ok(())
}

/* ── taking the task rows in ─────────────────────────────────────────── */

/// What [`reconcile`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Reconciled {
    /// Task rows this store did not have.
    pub(crate) imported: usize,
    /// Mirrored schedules an older binary edited.
    pub(crate) updated: usize,
    /// Mirrored schedules an older binary deleted.
    pub(crate) deleted: usize,
    /// Runs an older binary made, recorded.
    pub(crate) runs: usize,
}

/// Bring the schedules in step with the task rows; see the module docs.
pub(crate) fn reconcile(db: &Db) -> StoreResult<Reconciled> {
    db.schedules(|s| {
        let rows = read_rows(s)?;
        let present: HashSet<&str> = rows.iter().map(|(id, _)| id.as_str()).collect();
        let mut done = Reconciled::default();

        for (id, task) in &rows {
            let Some(task) = task else {
                tracing::warn!(task = %id, "a scheduled task row is not JSON; it stays where it is and is not run");
                continue;
            };
            match s.get(id)?.map(Stored::from_row) {
                None => {
                    if import(s, task)? {
                        done.runs += 1;
                    }
                    done.imported += 1;
                }
                Some(mut stored) if stored.is_known() && stored.body.as_ref().is_some_and(|body| body.mirrored) => {
                    let mut changed = false;
                    let edited = ms_of(&task.updated_at).zip(stored.body.as_ref().and_then(|body| ms_of(&body.updated_at)));
                    if edited.is_some_and(|(theirs, ours)| theirs > ours) {
                        apply(&mut stored, task);
                        changed = true;
                        done.updated += 1;
                    }
                    if let Some(run) = run_since(s, &stored, task)? {
                        store::put_run(s, &run)?;
                        changed = true;
                        done.runs += 1;
                    }
                    // An older binary that ran or skipped the task moved its
                    // next time on without touching `updatedAt`; the time
                    // kept here is then one it already dealt with.
                    if stored.status() == Some(ScheduleStatus::Active) {
                        let theirs = next_of(task);
                        if theirs.is_some_and(|theirs| stored.row.next_run_ms.is_none_or(|ours| theirs > ours)) {
                            stored.row.next_run_ms = theirs;
                            changed = true;
                        }
                    }
                    if note_problem(&mut stored, task) {
                        changed = true;
                    }
                    if changed {
                        store::put(s, &mut stored)?;
                    }
                }
                // Not mirrored, or not one this binary reads: the schedule is
                // the truth, and its next write settles the row.
                Some(_) => {}
            }
        }

        for row in s.all()? {
            let stored = Stored::from_row(row);
            let mirrored = stored.body.as_ref().is_some_and(|body| body.mirrored);
            // Not known whole, it is for a binary that knows it, or a person.
            if stored.is_known() && mirrored && !present.contains(stored.id()) {
                s.delete(stored.id())?;
                done.deleted += 1;
            }
        }
        Ok(done)
    })
}

/// The action a task's fields describe.
fn action_of(task: &ScheduledTask) -> ScheduleAction {
    ScheduleAction::StartSession(StartSessionAction {
        model: task.model.clone(),
        effort: task.effort.clone(),
        permission: task.permission.clone(),
        ..StartSessionAction::new(task.source, task.cwd.clone(), task.prompt.clone())
    })
}

/// When a task next runs, as the row says, for an enabled one.
fn next_of(task: &ScheduledTask) -> Option<i64> {
    task.enabled.then(|| task.next_run_at.as_ref().and_then(|at| ms_of(at))).flatten()
}

/// Store a task row as a schedule, with its id, and its last run as a run.
/// Says whether it had a run to bring.
fn import(s: &Schedules<'_>, task: &ScheduledTask) -> StoreResult<bool> {
    let mut body = Body {
        name: task.name.clone(),
        overlap: Some(if task.skip_if_busy {
            ScheduleOverlap::Skip
        } else {
            ScheduleOverlap::Allow
        }),
        missed: Some(ScheduleMissed::Skip),
        legacy_start: true,
        created_at: task.created_at.clone(),
        updated_at: task.updated_at.clone(),
        ..Body::default()
    };
    body.set_trigger(&ScheduleTrigger::Cron(task.expr.clone()));
    body.set_action(&action_of(task));
    let status = if task.enabled { ScheduleStatus::Active } else { ScheduleStatus::Paused };
    let now = ms(SystemTime::now());
    let mut stored = Stored::new(task.id.clone(), status, next_of(task), body, now);
    stored.row.created_ms = ms_of(&task.created_at).unwrap_or(now);
    note_problem(&mut stored, task);
    let run = run_since(s, &stored, task)?;
    if let Some(run) = &run {
        store::put_run(s, run)?;
    }
    store::put(s, &mut stored)?;
    Ok(run.is_some())
}

/// Take an older binary's edit of a mirrored task.
fn apply(stored: &mut Stored, task: &ScheduledTask) {
    let status = if task.enabled { ScheduleStatus::Active } else { ScheduleStatus::Paused };
    let now = ms(SystemTime::now());
    let expr_changed = !matches!(stored.trigger(), Some(ScheduleTrigger::Cron(expr)) if expr == task.expr);
    stored.set_status(status, now);
    stored.row.next_run_ms = next_of(task);
    let body = stored.body_mut();
    if expr_changed {
        body.problem = None;
        body.problem_at = None;
    }
    body.name = task.name.clone();
    body.set_trigger(&ScheduleTrigger::Cron(task.expr.clone()));
    body.set_action(&action_of(task));
    body.overlap = Some(if task.skip_if_busy {
        ScheduleOverlap::Skip
    } else {
        ScheduleOverlap::Allow
    });
    body.updated_at = task.updated_at.clone();
}

/// The run an older binary made after the newest one recorded here, if its
/// row says it made one.
fn run_since(s: &Schedules<'_>, stored: &Stored, task: &ScheduledTask) -> StoreResult<Option<Run>> {
    let Some(at) = task.last_run_at.as_ref().and_then(|at| ms_of(at)) else {
        return Ok(None);
    };
    let status = match task.last_status.0 {
        Some(TaskStatus::Ok) => ScheduleRunStatus::Started,
        Some(TaskStatus::SkippedBusy) => ScheduleRunStatus::SkippedBusy,
        Some(TaskStatus::SkippedMissed) => ScheduleRunStatus::SkippedMissed,
        Some(TaskStatus::Failed) => ScheduleRunStatus::Failed,
        Some(TaskStatus::InvalidExpression) | None => return Ok(None),
    };
    if store::newest_run(s, stored.id())?.is_some_and(|run| run.row.fired_ms >= at) {
        return Ok(None);
    }
    let session = (status == ScheduleRunStatus::Started)
        .then(|| task.last_session_id.as_ref().map(|id| key_of(task.source, id)))
        .flatten();
    let error = (status == ScheduleRunStatus::Failed).then(|| task.last_error.0.clone()).flatten();
    Ok(Some(Run::new(NewRun {
        id: new_id(),
        schedule_id: stored.id(),
        scheduled_ms: at,
        fired_ms: at,
        trigger: ScheduleRunTrigger::Timer,
        status,
        session_ref: session,
        error,
    })))
}

/// An expression an older binary said does not parse, kept as the schedule's
/// problem, with no next time. Says whether that changed anything.
///
/// The older binary leaves the status in place when the task is edited, so a
/// status older than the task's last edit is about an expression since
/// replaced, and says nothing about this one.
fn note_problem(stored: &mut Stored, task: &ScheduledTask) -> bool {
    if task.last_status.0 != Some(TaskStatus::InvalidExpression) {
        return false;
    }
    let said = task.last_run_at.as_ref().and_then(|at| ms_of(at));
    if ms_of(&task.updated_at).zip(said).is_some_and(|(edited, said)| edited > said) {
        return false;
    }
    let at = task.last_run_at.0.clone();
    let body = stored.body_mut();
    if body.problem_at == at {
        return false;
    }
    body.problem = task.last_error.0.clone().or_else(|| Some("the schedule does not parse".to_string()));
    body.problem_at = at;
    stored.row.next_run_ms = None;
    true
}

#[cfg(test)]
mod tests;
