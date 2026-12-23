//! Schedules and their runs, as this binary reads and writes them.
//!
//! The SQL is `droppen_instance::db`'s ([`Schedules`]); this is what the rows
//! mean. Every change to a schedule goes through [`put`], which writes the row
//! an older binary reads ([`super::legacy::mirror`]) in the same transaction,
//! and a row this binary does not know all of ([`super::compat`]) is never
//! written back at all: it is listed as unsupported, fired never, and only
//! ever deleted whole, by someone who asked.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};

use droppen_base::time::{iso8601, parse_iso};
use droppen_http::openapi_ext::Nullable;
use droppen_instance::db::{Db, RunRow, ScheduleRow, Schedules, StoreResult};
use droppen_instance::paths::Paths;

use super::compat;
use super::model::{
    Body, RunBody, Schedule, ScheduleAction, ScheduleList, ScheduleRun, ScheduleRunArchive, ScheduleRunOutcome, ScheduleRunStatus,
    ScheduleRunTrigger, ScheduleStatus, ScheduleTrigger, UnsupportedSchedule,
};

/// How many schedules that are not yet completed or expired one instance may
/// hold. Finished ones do not count: a one-shot a week is fifty a year, and
/// they are removed ninety days after they finish ([`FINISHED_KEPT_FOR`]).
pub(crate) const MAX_SCHEDULES: usize = 200;

/// How long a run is kept, whatever its schedule.
pub(crate) const RUNS_KEPT_FOR: Duration = Duration::from_secs(90 * 24 * 3600);

/// How long a completed or expired schedule is kept, with its runs.
pub(crate) const FINISHED_KEPT_FOR: Duration = Duration::from_secs(90 * 24 * 3600);

/// This instance's database.
pub(crate) fn db(paths: &Paths) -> Arc<Db> {
    droppen_instance::db::at(paths.instance_db())
}

/// `time` in milliseconds since the epoch.
pub(crate) fn ms(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0, |since| i64::try_from(since.as_millis()).unwrap_or(i64::MAX))
}

/// The instant `ms` milliseconds after the epoch.
pub(crate) fn time_of(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap_or(0))
}

/// `ms` as the ISO-8601 every other stamp in this server is.
pub(crate) fn iso_ms(ms: i64) -> String {
    iso8601(time_of(ms))
}

/// A stamp in milliseconds, if it reads as one.
pub(crate) fn ms_of(stamp: &str) -> Option<i64> {
    parse_iso(stamp).map(ms)
}

/// A schedule row, decoded as far as this binary can.
#[derive(Debug, Clone)]
pub(crate) struct Stored {
    /// The row as it is in the table.
    pub(crate) row: ScheduleRow,
    /// Its payload, or `None` when it is not one this binary can read.
    pub(crate) body: Option<Body>,
    /// What of it this binary does not know ([`compat::read`]).
    unknown: Vec<String>,
}

impl Stored {
    /// Decode a row.
    pub(crate) fn from_row(row: ScheduleRow) -> Self {
        let (body, unknown) = compat::read(&row.state, &row.payload);
        Self { row, body, unknown }
    }

    /// A new schedule's row, ready for [`insert`].
    pub(crate) fn new(id: String, state: ScheduleStatus, next_run_ms: Option<i64>, body: Body, now_ms: i64) -> Self {
        let row = ScheduleRow {
            id,
            state: state.as_str().to_string(),
            next_run_ms,
            action_kind: body.action_kind(),
            target_ref: body.target_ref(),
            created_ms: now_ms,
            updated_ms: now_ms,
            finished_ms: None,
            payload: String::new(),
        };
        Self {
            row,
            body: Some(body),
            unknown: Vec::new(),
        }
    }

    /// Its id.
    pub(crate) fn id(&self) -> &str {
        &self.row.id
    }

    /// Its state, if it is one this binary knows.
    pub(crate) fn status(&self) -> Option<ScheduleStatus> {
        ScheduleStatus::parse(&self.row.state)
    }

    /// Its trigger, if this binary can read it.
    pub(crate) fn trigger(&self) -> Option<ScheduleTrigger> {
        self.body.as_ref()?.trigger()
    }

    /// Its action, if this binary can run it.
    pub(crate) fn action(&self) -> Option<ScheduleAction> {
        self.body.as_ref()?.action()
    }

    /// Whether everything about it is something this binary understands: only
    /// then is it fired, changed or written back. No is never without a reason
    /// for [`Stored::unsupported`] to give.
    pub(crate) fn is_known(&self) -> bool {
        self.unknown.is_empty()
    }

    /// The wire shape of a schedule [`Stored::is_known`] says no to.
    pub(crate) fn unsupported(&self) -> UnsupportedSchedule {
        let name = match &self.body {
            Some(body) => body.name.clone(),
            // One value of it does not read; its name still may.
            None => serde_json::from_str::<Value>(&self.row.payload)
                .ok()
                .and_then(|payload| payload.get("name")?.as_str().map(str::to_owned))
                .unwrap_or_default(),
        };
        UnsupportedSchedule {
            id: self.row.id.clone(),
            name,
            unknown: self.unknown.clone(),
            reason: format!(
                "this version of Droppen does not know what this schedule uses ({}); a newer version made it. It is kept as it is and does not run here; it runs again once Droppen is updated",
                self.unknown.join(", ")
            ),
        }
    }

    /// The body, for a schedule [`Stored::is_known`] said yes to.
    pub(crate) fn body_mut(&mut self) -> &mut Body {
        self.body.get_or_insert_with(Body::default)
    }

    /// Set its state, and when it finished if that is what it did.
    pub(crate) fn set_status(&mut self, status: ScheduleStatus, now_ms: i64) {
        let was_finished = self.status().is_some_and(ScheduleStatus::is_finished);
        self.row.state = status.as_str().to_string();
        if status.is_finished() {
            if !was_finished || self.row.finished_ms.is_none() {
                self.row.finished_ms = Some(now_ms);
                self.body_mut().finished_at = Some(iso_ms(now_ms));
            }
            self.row.next_run_ms = None;
        } else {
            self.row.finished_ms = None;
            self.body_mut().finished_at = None;
        }
    }

    /// The row as it will be written: the columns follow the body.
    fn to_row(&self) -> ScheduleRow {
        let mut row = self.row.clone();
        if let Some(body) = &self.body {
            row.action_kind = body.action_kind();
            row.target_ref = body.target_ref();
            row.updated_ms = ms_of(&body.updated_at).unwrap_or(row.updated_ms);
            row.payload = serde_json::to_string(body).unwrap_or_else(|_| "{}".to_string());
        }
        row
    }

    /// The wire shape, with `last_run`, for a schedule this binary knows.
    pub(crate) fn to_wire(&self, last_run: Option<ScheduleRun>) -> Option<Schedule> {
        let body = self.body.as_ref()?;
        Some(Schedule {
            id: self.row.id.clone(),
            name: body.name.clone(),
            state: self.status()?,
            trigger: body.trigger()?,
            jitter_seconds: body.jitter_seconds,
            action: body.action()?,
            overlap: body.overlap(),
            missed: body.missed(),
            expires_at: Nullable(body.expires_at.clone()),
            max_runs: Nullable(body.max_runs),
            run_count: body.run_count,
            legacy_start: body.legacy_start,
            created_by: Nullable(body.parties.created_by.clone()),
            approval: Nullable(body.approval.clone()),
            notify_on_failure: Nullable(body.parties.notify_on_failure.clone()),
            created_at: body.created_at.clone(),
            updated_at: body.updated_at.clone(),
            next_run_at: Nullable(self.row.next_run_ms.map(iso_ms)),
            finished_at: Nullable(body.finished_at.clone()),
            problem: Nullable(body.problem.clone()),
            last_run: Nullable(last_run),
        })
    }
}

/// What a run about to be written is made of.
#[derive(Debug, Clone)]
pub(crate) struct NewRun<'a> {
    /// Its id.
    pub(crate) id: String,
    /// The schedule it belongs to.
    pub(crate) schedule_id: &'a str,
    /// The time it was for.
    pub(crate) scheduled_ms: i64,
    /// When it fired.
    pub(crate) fired_ms: i64,
    /// What fired it.
    pub(crate) trigger: ScheduleRunTrigger,
    /// What it did.
    pub(crate) status: ScheduleRunStatus,
    /// The session it started or sent its message to, if any.
    pub(crate) session_ref: Option<String>,
    /// Why it failed, if it did.
    pub(crate) error: Option<String>,
}

/// One run, decoded.
#[derive(Debug, Clone)]
pub(crate) struct Run {
    /// The row as it is in the table.
    pub(crate) row: RunRow,
    /// Its payload, as far as this binary reads it. Written by the setters
    /// only, so that what they set is not taken for what could not be read.
    body: RunBody,
    /// The keys of its payload whose value this binary cannot read and has not
    /// set, written back as they were.
    unread: Map<String, Value>,
}

impl Run {
    /// Decode a row. A key whose value does not read, such as a trigger only a
    /// newer binary has, costs that key and not the rest.
    pub(crate) fn from_row(row: RunRow) -> Self {
        if let Ok(body) = serde_json::from_str::<RunBody>(&row.payload) {
            return Self {
                row,
                body,
                unread: Map::new(),
            };
        }
        let payload = serde_json::from_str::<Map<String, Value>>(&row.payload).unwrap_or_default();
        let (read, unread): (Map<_, _>, Map<_, _>) = payload
            .into_iter()
            .partition(|(key, value)| serde_json::from_value::<RunBody>(Value::Object(Map::from_iter([(key.clone(), value.clone())]))).is_ok());
        let body = serde_json::from_value(Value::Object(read)).unwrap_or_default();
        Self { row, body, unread }
    }

    /// A run about to be written.
    pub(crate) fn new(new: NewRun<'_>) -> Self {
        let body = RunBody {
            trigger: Some(new.trigger),
            late_by_ms: u64::try_from(new.fired_ms.saturating_sub(new.scheduled_ms)).unwrap_or(0),
            error: new.error,
            ..RunBody::default()
        };
        let row = RunRow {
            id: new.id,
            schedule_id: new.schedule_id.to_string(),
            scheduled_ms: new.scheduled_ms,
            fired_ms: new.fired_ms,
            status: new.status.as_str().to_string(),
            session_ref: new.session_ref,
            finished_ms: None,
            outcome: None,
            payload: String::new(),
        };
        Self {
            row,
            body,
            unread: Map::new(),
        }
    }

    /// Its payload, as far as this binary reads it.
    pub(crate) fn body(&self) -> &RunBody {
        &self.body
    }

    /// Set its message's id in the session's queue.
    pub(crate) fn set_qid(&mut self, qid: String) {
        self.unread.remove("qid");
        self.body.qid = Some(qid);
    }

    /// Set why it failed, or how its first turn did.
    pub(crate) fn set_error(&mut self, error: Option<String>) {
        self.unread.remove("error");
        self.body.error = error;
    }

    /// Set what its start had to say.
    pub(crate) fn set_warning(&mut self, warning: Option<String>) {
        self.unread.remove("warning");
        self.body.warning = warning;
    }

    /// Set where archiving its session has got to.
    pub(crate) fn set_archive(&mut self, archive: Option<ScheduleRunArchive>) {
        self.unread.remove("archive");
        self.body.archive = archive;
    }

    /// Set when the next try to archive its session is due.
    pub(crate) fn set_archive_due(&mut self, due_ms: Option<i64>) {
        self.unread.remove("archiveDueMs");
        self.body.archive_due_ms = due_ms;
    }

    /// Set why its session is not archived yet.
    pub(crate) fn set_archive_error(&mut self, error: Option<String>) {
        self.unread.remove("archiveError");
        self.body.archive_error = error;
    }

    /// What it did, if this binary knows the word.
    pub(crate) fn status(&self) -> Option<ScheduleRunStatus> {
        ScheduleRunStatus::parse(&self.row.status)
    }

    /// The row as it will be written.
    fn to_row(&self) -> RunRow {
        let mut row = self.row.clone();
        let mut payload = serde_json::to_value(&self.body).unwrap_or_default();
        if let Some(payload) = payload.as_object_mut() {
            payload.extend(self.unread.clone());
        }
        row.payload = payload.to_string();
        row
    }

    /// The wire shape, for a run whose status this binary knows.
    pub(crate) fn to_wire(&self) -> Option<ScheduleRun> {
        let row = &self.row;
        Some(ScheduleRun {
            run_id: row.id.clone(),
            schedule_id: row.schedule_id.clone(),
            scheduled_for: iso_ms(row.scheduled_ms),
            fired_at: iso_ms(row.fired_ms),
            trigger: self.body.trigger.unwrap_or(ScheduleRunTrigger::Timer),
            status: self.status()?,
            late_by_ms: self.body.late_by_ms,
            session_ref: Nullable(row.session_ref.clone()),
            qid: Nullable(self.body.qid.clone()),
            outcome: Nullable(row.outcome.as_deref().and_then(ScheduleRunOutcome::parse)),
            finished_at: Nullable(row.finished_ms.map(iso_ms)),
            duration_ms: Nullable(
                row.finished_ms
                    .map(|finished| u64::try_from(finished.saturating_sub(row.fired_ms)).unwrap_or(0)),
            ),
            error: Nullable(self.body.error.clone()),
            warning: Nullable(self.body.warning.clone()),
            archive: Nullable(self.body.archive),
            archive_error: Nullable(self.body.archive_error.clone()),
        })
    }
}

/// Write a schedule this binary knows, and the row an older binary reads for
/// it, in the transaction `s` is.
pub(crate) fn put(s: &Schedules<'_>, stored: &mut Stored) -> StoreResult<()> {
    super::legacy::mirror(s, stored)?;
    s.put(&stored.to_row())
}

/// Write a run, and trim its schedule's oldest.
pub(crate) fn put_run(s: &Schedules<'_>, run: &Run) -> StoreResult<()> {
    s.put_run(&run.to_row())
}

/// A schedule's newest run, decoded.
pub(crate) fn newest_run(s: &Schedules<'_>, schedule_id: &str) -> StoreResult<Option<Run>> {
    Ok(s.newest_run(schedule_id, None)?.map(Run::from_row))
}

/// The newest run of a schedule that started a session.
pub(crate) fn newest_started(s: &Schedules<'_>, schedule_id: &str) -> StoreResult<Option<Run>> {
    Ok(s.newest_run(schedule_id, Some(ScheduleRunStatus::Started.as_str()))?.map(Run::from_row))
}

/// The newest run of a schedule whose message went to `session_ref`.
pub(crate) fn newest_message(s: &Schedules<'_>, schedule_id: &str, session_ref: &str) -> StoreResult<Option<Run>> {
    Ok(s.newest_message_run(schedule_id, session_ref)?.map(Run::from_row))
}

/// One schedule, decoded.
pub(crate) fn get(db: &Db, id: &str) -> StoreResult<Option<Stored>> {
    db.schedules_read(|s| Ok(s.get(id)?.map(Stored::from_row)))
}

/// Every schedule, oldest first: the ones this binary understands, each with
/// its newest run, and the ones it does not.
pub(crate) fn list(db: &Db) -> StoreResult<ScheduleList> {
    db.schedules_read(|s| {
        let (mut schedules, mut unsupported) = (Vec::new(), Vec::new());
        for row in s.all()? {
            let stored = Stored::from_row(row);
            if !stored.is_known() {
                unsupported.push(stored.unsupported());
                continue;
            }
            let last = newest_run(s, stored.id())?.and_then(|run| run.to_wire());
            schedules.extend(stored.to_wire(last));
        }
        Ok(ScheduleList {
            total: schedules.len(),
            schedules,
            unsupported,
        })
    })
}

/// The schedules whose runs go to `session` ([`Body::addresses`]) as long as
/// nobody changes them: those that are active, or will be once approved.
pub(crate) fn addressing(db: &Db, session: &str) -> StoreResult<Vec<Stored>> {
    db.schedules_read(|s| {
        let runs_on = |stored: &Stored| {
            let then = stored.body.as_ref().and_then(|body| body.approval.as_ref()).map(|approval| approval.then);
            then.or(stored.status()) == Some(ScheduleStatus::Active)
        };
        let goes_to = |stored: &Stored| stored.body.as_ref().is_some_and(|body| body.addresses(session));
        Ok(s.all()?
            .into_iter()
            .map(Stored::from_row)
            .filter(|stored| stored.is_known() && runs_on(stored) && goes_to(stored))
            .collect())
    })
}

/// One schedule's wire shape, if this binary understands it.
pub(crate) fn wire(s: &Schedules<'_>, stored: &Stored) -> StoreResult<Option<Schedule>> {
    let last = newest_run(s, stored.id())?.and_then(|run| run.to_wire());
    Ok(stored.to_wire(last))
}

/// Why a schedule was not stored, or not changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refused {
    /// The instance already holds [`MAX_SCHEDULES`] unfinished schedules.
    Full,
}

/// The schedule `who` created under `key`, if it is still there.
pub(crate) fn created_under(db: &Db, who: &str, key: &str) -> StoreResult<Option<Stored>> {
    db.schedules_read(|s| created_in(s, who, key))
}

/// [`created_under`], inside a transaction already open.
fn created_in(s: &Schedules<'_>, who: &str, key: &str) -> StoreResult<Option<Stored>> {
    Ok(s.all()?.into_iter().map(Stored::from_row).find(|stored| {
        stored
            .body
            .as_ref()
            .is_some_and(|body| body.parties.created_by.as_deref() == Some(who) && body.parties.create_key.as_deref() == Some(key))
    }))
}

/// Store a new schedule, unless the instance is full, and hand it back as
/// written. Its name is `name` called with how many schedules there are, so a
/// default name can count them. One its creator already made under the same key
/// is handed back in its place.
pub(crate) fn insert(db: &Db, mut stored: Stored, name: impl FnOnce(usize) -> String) -> StoreResult<Result<Stored, Refused>> {
    db.schedules(|s| {
        let from = stored.body_mut().parties.clone();
        if let (Some(who), Some(key)) = (from.created_by, from.create_key) {
            if let Some(made) = created_in(s, &who, &key)? {
                return Ok(Ok(made));
            }
        }
        if s.unfinished_count()? >= MAX_SCHEDULES {
            return Ok(Err(Refused::Full));
        }
        let count = s.all()?.len();
        stored.body_mut().name = name(count);
        put(s, &mut stored)?;
        Ok(Ok(stored))
    })
}

/// Change one schedule this binary understands, in one transaction.
///
/// `change` answers `Ok(None)` for "nothing to do", and then nothing is
/// written; an error from it is handed back, and nothing is written either. A
/// schedule that is not there, or not one this binary understands, is
/// `Ok(None)` too. A change that brings a completed or expired schedule back
/// is [`Refused::Full`] when the instance already holds [`MAX_SCHEDULES`]
/// unfinished ones: counted here, in the transaction, so two requests cannot
/// both take the last place.
pub(crate) fn update<T, E: From<Refused>>(
    db: &Db,
    id: &str,
    change: impl FnOnce(&mut Stored) -> Result<Option<T>, E>,
) -> StoreResult<Result<Option<T>, E>> {
    db.schedules(|s| {
        let Some(row) = s.get(id)? else { return Ok(Ok(None)) };
        let mut stored = Stored::from_row(row);
        if !stored.is_known() {
            return Ok(Ok(None));
        }
        let was_finished = stored.status().is_some_and(ScheduleStatus::is_finished);
        let out = match change(&mut stored) {
            Ok(Some(out)) => out,
            other => return Ok(other),
        };
        let finished = stored.status().is_some_and(ScheduleStatus::is_finished);
        if was_finished && !finished && s.unfinished_count()? >= MAX_SCHEDULES {
            return Ok(Err(Refused::Full.into()));
        }
        put(s, &mut stored)?;
        Ok(Ok(Some(out)))
    })
}

/// Remove a schedule, every run it has and its older-binary row. Sessions it
/// started are left alone. Says whether it was there.
pub(crate) fn delete(db: &Db, id: &str) -> StoreResult<bool> {
    db.schedules(|s| delete_in(s, id))
}

/// [`delete`], inside a transaction already open. The older binary's row goes
/// whether or not this one can read that there is one: left behind, it would
/// be taken in as a new schedule at the next start.
pub(crate) fn delete_in(s: &Schedules<'_>, id: &str) -> StoreResult<bool> {
    let there = s.delete(id)?;
    if there {
        s.delete_legacy(id)?;
    }
    Ok(there)
}

/// The runs of a schedule, newest first.
pub(crate) fn runs(db: &Db, schedule_id: &str, before_ms: Option<i64>, limit: usize) -> StoreResult<Vec<ScheduleRun>> {
    db.schedules_read(|s| {
        Ok(s.runs(schedule_id, before_ms, limit)?
            .into_iter()
            .filter_map(|row| Run::from_row(row).to_wire())
            .collect())
    })
}

/// Note how the first turn of `session_ref` ended, on the run that started
/// it. Says whether there was one.
pub(crate) fn finish_first_turn(db: &Db, session_ref: &str, outcome: ScheduleRunOutcome, error: Option<String>, at_ms: i64) -> StoreResult<bool> {
    db.schedules(|s| {
        let Some(row) = s.open_run_of_session(session_ref)? else {
            return Ok(false);
        };
        let mut run = Run::from_row(row);
        run.row.finished_ms = Some(at_ms.max(run.row.fired_ms));
        run.row.outcome = Some(outcome.as_str().to_string());
        if error.is_some() {
            run.set_error(error);
        }
        put_run(s, &run)?;
        Ok(true)
    })
}

/// Remove runs older than [`RUNS_KEPT_FOR`] and schedules that finished more
/// than [`FINISHED_KEPT_FOR`] ago, less those this binary does not know all
/// of: how long a newer one keeps them is not known either. Says how many of
/// each.
pub(crate) fn prune(db: &Db, now: SystemTime) -> StoreResult<(usize, usize)> {
    db.schedules(|s| {
        let runs = s.delete_runs_before(ms(now.checked_sub(RUNS_KEPT_FOR).unwrap_or(UNIX_EPOCH)))?;
        let mut schedules = 0;
        for id in s.finished_before(ms(now.checked_sub(FINISHED_KEPT_FOR).unwrap_or(UNIX_EPOCH)))? {
            if s.get(&id)?.is_some_and(|row| Stored::from_row(row).is_known()) {
                schedules += usize::from(delete_in(s, &id)?);
            }
        }
        Ok((runs, schedules))
    })
}

#[cfg(test)]
mod tests;
