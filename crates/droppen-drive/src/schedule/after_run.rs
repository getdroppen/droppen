//! What becomes of a session a schedule started once its turn is over, for a
//! schedule with `afterRun: archive`.
//!
//! The run that started the session is marked `pending`. When a turn of the
//! session ends, the run is due [`ARCHIVE_AFTER`] later: the wait is for the
//! session's status receipt to reach its `reportTo` first. The runner's tick
//! then archives the session with the checks `archive_session` makes, never by
//! force. A session that is not idle by then — working, with a message queued
//! or a question waiting — stays: the refusal is kept on the run, and the next
//! turn that ends makes it due again. A session whose process went away
//! before its first turn ended is as over as one whose turn did, and a server
//! that starts tries again what a stop cut short ([`resume`]).
//! [`GIVE_UP_AFTER`] the run, it is given up.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use droppen_instance::db::{Db, StoreResult};
use droppen_sessions::Source;

use super::model::ScheduleRunArchive;
use super::store::{self, ms, Run};
use super::ScheduleState;

/// How long after a turn ends its session is archived.
pub(crate) const ARCHIVE_AFTER: Duration = Duration::from_secs(60);

/// How long after its run a session still not archived is given up on.
pub(crate) const GIVE_UP_AFTER: Duration = Duration::from_secs(24 * 3600);

/// A duration in the store's milliseconds.
fn millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

/// Note that a turn of `session_ref` ended at `at_ms`: the run that started
/// it, if it is waiting to archive it, is due [`ARCHIVE_AFTER`] later. Says
/// whether that changed anything.
pub(crate) fn turn_ended(db: &Db, session_ref: &str, at_ms: i64) -> StoreResult<bool> {
    db.schedules(|s| {
        let Some(row) = s.newest_run_of_session(session_ref)? else {
            return Ok(false);
        };
        let mut run = Run::from_row(row);
        let due = at_ms.saturating_add(millis(ARCHIVE_AFTER));
        if run.body.archive != Some(ScheduleRunArchive::Pending) || run.body.archive_due_ms == Some(due) {
            return Ok(false);
        }
        run.body.archive_due_ms = Some(due);
        store::put_run(s, &run)?;
        Ok(true)
    })
}

/// Make due again, at the start of the server, the runs still waiting to
/// archive a session whose first turn is over: one taken when the server
/// stopped is due no more and was never archived. One refused before the stop
/// gets another try too, with the same checks. Says how many.
pub(crate) fn resume(db: &Db, now: SystemTime) -> StoreResult<usize> {
    let due = ms(now).saturating_add(millis(ARCHIVE_AFTER));
    db.schedules(|s| {
        let mut resumed = 0;
        for row in s.runs_waiting_to_archive()? {
            let mut run = Run::from_row(row);
            if run.row.outcome.is_some() && run.body.archive_due_ms.is_none() {
                run.body.archive_due_ms = Some(due);
                store::put_run(s, &run)?;
                resumed += 1;
            }
        }
        Ok(resumed)
    })
}

/// The runs whose session is due to be archived at `now`, taken: none is due
/// any more, so the next tick does not take it again. A run past
/// [`GIVE_UP_AFTER`] is given up instead.
pub(crate) fn take_due(db: &Db, now: SystemTime) -> StoreResult<Vec<Run>> {
    let now_ms = ms(now);
    db.schedules(|s| {
        let mut taken = Vec::new();
        for row in s.runs_waiting_to_archive()? {
            let mut run = Run::from_row(row);
            if now_ms.saturating_sub(run.row.fired_ms) > millis(GIVE_UP_AFTER) {
                run.body.archive = Some(ScheduleRunArchive::GaveUp);
                run.body.archive_due_ms = None;
                store::put_run(s, &run)?;
            } else if run.body.archive_due_ms.is_some_and(|due| due <= now_ms) {
                run.body.archive_due_ms = None;
                store::put_run(s, &run)?;
                taken.push(run);
            }
        }
        Ok(taken)
    })
}

/// Archive the session `run` started, and write down what came of it.
pub(crate) async fn archive(state: &ScheduleState, run: Run) {
    let Some((source, id)) = run
        .row
        .session_ref
        .as_deref()
        .and_then(|session| session.split_once('/'))
        .and_then(|(source, id)| Some((Source::parse(source)?, id.to_string())))
    else {
        return;
    };
    let schedule_ref = format!("schedule/{}", run.row.schedule_id);
    let outcome =
        crate::agents::routes::archive_for_schedule(Arc::clone(&state.drive), Arc::clone(&state.global), source, id.clone(), schedule_ref).await;
    let (archive, error) = match outcome {
        Ok(()) => {
            tracing::info!(schedule = %run.row.schedule_id, session = %id, "archived a session its schedule started, its turn over");
            (ScheduleRunArchive::Archived, None)
        }
        Err(refusal) => {
            let why = super::launch::refusal_text(&refusal);
            tracing::info!(schedule = %run.row.schedule_id, session = %id, why, "a session its schedule started is not idle; archiving it after its next turn");
            (ScheduleRunArchive::Pending, Some(why))
        }
    };
    let written = store::db(&state.paths).schedules(|s| {
        // As it is now, not as it was taken: a turn may have ended meanwhile.
        let Some(row) = s.newest_run_of_session(run.row.session_ref.as_deref().unwrap_or_default())? else {
            return Ok(());
        };
        let mut now = Run::from_row(row);
        if now.row.id != run.row.id {
            return Ok(());
        }
        now.body.archive = Some(archive);
        now.body.archive_error = error;
        if archive == ScheduleRunArchive::Archived {
            now.body.archive_due_ms = None;
        }
        store::put_run(s, &now)
    });
    if let Err(error) = written {
        tracing::warn!(schedule = %run.row.schedule_id, %error, "cannot note what came of archiving a scheduled session");
    }
}

#[cfg(test)]
mod tests;
