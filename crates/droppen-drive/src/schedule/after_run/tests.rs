use std::time::{Duration, SystemTime};

use droppen_http::error::ApiError;

use super::*;
use crate::schedule::model::{ScheduleRunOutcome, ScheduleRunStatus, ScheduleRunTrigger};
use crate::schedule::store::NewRun;
use crate::schedule::testing::{self, paths, task};

/// A started run of schedule `t` that made `session`, fired at `fired_ms`.
fn started(db: &Db, session: &str, fired_ms: i64, archive: Option<ScheduleRunArchive>, due_ms: Option<i64>) {
    let mut run = Run::new(NewRun {
        id: format!("run-{session}"),
        schedule_id: "t",
        scheduled_ms: fired_ms,
        fired_ms,
        trigger: ScheduleRunTrigger::Timer,
        status: ScheduleRunStatus::Started,
        session_ref: Some(session.to_string()),
        error: None,
    });
    run.set_archive(archive);
    run.set_archive_due(due_ms);
    db.schedules(|s| store::put_run(s, &run)).expect("write the run");
}

/// The run that made `session`, as stored.
fn run_of(db: &Db, session: &str) -> Run {
    let row = db
        .schedules_read(|s| s.newest_run_of_session(session))
        .expect("read")
        .expect("the run is there");
    Run::from_row(row)
}

#[test]
fn a_turn_that_ends_makes_a_waiting_run_due_a_minute_later() {
    let (_dir, paths) = paths();
    let db = store::db(&paths);
    testing::put(&db, task("t", "0 9 * * *", "/w"));
    started(&db, "claude/waits", 1_000, Some(ScheduleRunArchive::Pending), None);
    started(&db, "claude/keeps", 1_000, None, None);

    assert!(turn_ended(&db, "claude/waits", 5_000).expect("note"));
    assert_eq!(run_of(&db, "claude/waits").body().archive_due_ms, Some(65_000));
    assert!(
        !turn_ended(&db, "claude/waits", 5_000).expect("note"),
        "the same end twice changes nothing"
    );
    assert!(turn_ended(&db, "claude/waits", 90_000).expect("note"), "a later turn moves it on");
    assert_eq!(run_of(&db, "claude/waits").body().archive_due_ms, Some(150_000));
    assert!(
        !turn_ended(&db, "claude/waits", 60_000).expect("note"),
        "an earlier turn whose end is written late does not bring it forward"
    );
    assert_eq!(run_of(&db, "claude/waits").body().archive_due_ms, Some(150_000));

    assert!(!turn_ended(&db, "claude/keeps", 5_000).expect("note"), "a run that keeps its session");
    assert_eq!(run_of(&db, "claude/keeps").body().archive_due_ms, None);
}

/// A server stopped between taking a run and archiving its session leaves
/// it waiting and due no more; the next start makes it due again. A run whose
/// first turn is still going keeps waiting for that.
#[test]
fn a_run_taken_before_a_stop_is_due_again_after_the_next_start() {
    let (_dir, paths) = paths();
    let db = store::db(&paths);
    testing::put(&db, task("t", "0 9 * * *", "/w"));
    let now = SystemTime::now();
    let fired = ms(now) - 120_000;
    started(&db, "claude/taken", fired, Some(ScheduleRunArchive::Pending), None);
    started(&db, "claude/going", fired, Some(ScheduleRunArchive::Pending), None);
    started(&db, "claude/kept", fired, None, None);
    for over in ["claude/taken", "claude/kept"] {
        store::finish_first_turn(&db, over, ScheduleRunOutcome::Completed, None, fired).expect("note");
    }

    assert_eq!(resume(&db, now).expect("resume"), 1);
    assert_eq!(run_of(&db, "claude/taken").body().archive_due_ms, Some(ms(now) + 60_000));
    assert_eq!(run_of(&db, "claude/going").body().archive_due_ms, None, "its turn is not over");
    assert_eq!(run_of(&db, "claude/kept").body().archive_due_ms, None);
    assert_eq!(resume(&db, now).expect("resume"), 0, "one already due keeps its time");
}

#[test]
fn a_due_run_is_taken_once_and_one_a_day_old_is_given_up() {
    let (_dir, paths) = paths();
    let db = store::db(&paths);
    testing::put(&db, task("t", "0 9 * * *", "/w"));
    let now = SystemTime::now();
    let at = |ago: Duration| ms(now - ago);
    started(
        &db,
        "claude/due",
        at(Duration::from_secs(120)),
        Some(ScheduleRunArchive::Pending),
        Some(ms(now) - 1),
    );
    started(
        &db,
        "claude/later",
        at(Duration::from_secs(60)),
        Some(ScheduleRunArchive::Pending),
        Some(ms(now) + 30_000),
    );
    started(
        &db,
        "claude/waiting",
        at(Duration::from_secs(60)),
        Some(ScheduleRunArchive::Pending),
        None,
    );
    started(
        &db,
        "claude/old",
        at(Duration::from_secs(25 * 3600)),
        Some(ScheduleRunArchive::Pending),
        None,
    );

    let taken = take_due(&db, now).expect("take");
    assert_eq!(
        taken.iter().map(|run| run.row.session_ref.as_deref()).collect::<Vec<_>>(),
        [Some("claude/due")]
    );
    assert!(take_due(&db, now).expect("take").is_empty(), "not taken twice");
    assert_eq!(run_of(&db, "claude/old").body().archive, Some(ScheduleRunArchive::GaveUp));
    assert_eq!(run_of(&db, "claude/later").body().archive_due_ms, Some(ms(now) + 30_000));
    assert_eq!(run_of(&db, "claude/waiting").body().archive, Some(ScheduleRunArchive::Pending));
}

/// What came of a try goes onto the run as it is by then: one given up
/// meanwhile stays given up, unless its session was archived after all.
#[test]
fn a_run_given_up_meanwhile_stays_so_unless_its_session_was_archived() {
    let (_dir, paths) = paths();
    let db = store::db(&paths);
    testing::put(&db, task("t", "0 9 * * *", "/w"));
    let now = SystemTime::now();
    started(&db, "claude/s", ms(now), Some(ScheduleRunArchive::GaveUp), None);
    let taken = run_of(&db, "claude/s");

    for late in [
        NotYet::Refused(ApiError::conflict("the session is working")),
        NotYet::Outstanding("sessions that report to it have not finished: claude/x".to_string()),
    ] {
        write_down(&db, &taken, Err(late), now).expect("write");
        let run = run_of(&db, "claude/s");
        assert_eq!(
            (run.body().archive, run.body().archive_due_ms, run.body().archive_error.clone()),
            (Some(ScheduleRunArchive::GaveUp), None, None)
        );
    }
    write_down(&db, &taken, Ok(()), now).expect("write");
    assert_eq!(run_of(&db, "claude/s").body().archive, Some(ScheduleRunArchive::Archived));
}

/// The reason a newer binary left for a session not archived yet is gone once
/// it is archived, though this binary cannot read it.
#[test]
fn an_archived_run_keeps_no_reason_it_was_not() {
    let (_dir, paths) = paths();
    let db = store::db(&paths);
    testing::put(&db, task("t", "0 9 * * *", "/w"));
    let now = SystemTime::now();
    started(&db, "claude/s", ms(now), Some(ScheduleRunArchive::Pending), None);
    let payload = || run_of(&db, "claude/s").row.payload;
    let mut newer: serde_json::Value = serde_json::from_str(&payload()).expect("json");
    newer["archiveError"] = serde_json::json!({"code": "busy"});
    let row = droppen_instance::db::RunRow {
        payload: newer.to_string(),
        ..run_of(&db, "claude/s").row
    };
    db.schedules(|s| s.put_run(&row)).expect("as a newer binary left it");

    write_down(&db, &run_of(&db, "claude/s"), Ok(()), now).expect("write");
    let after: serde_json::Value = serde_json::from_str(&payload()).expect("json");
    assert_eq!(
        (&after["archive"], &after["archiveError"]),
        (&serde_json::json!("archived"), &serde_json::Value::Null)
    );
}

/// A session that is not idle waits for its next turn to end; an idle one
/// that is still waited on is looked at again in a minute, or a minute after
/// the turn that ended during the try, whichever is later.
#[test]
fn only_a_session_still_waited_on_is_due_again_without_a_turn() {
    let (_dir, paths) = paths();
    let db = store::db(&paths);
    testing::put(&db, task("t", "0 9 * * *", "/w"));
    let now = SystemTime::now();
    let outstanding = || Err(NotYet::Outstanding("still waited on".to_string()));
    started(&db, "claude/s", ms(now), Some(ScheduleRunArchive::Pending), None);
    let taken = run_of(&db, "claude/s");

    write_down(&db, &taken, Err(NotYet::Refused(ApiError::conflict("it is working"))), now).expect("write");
    let run = run_of(&db, "claude/s");
    assert_eq!(
        (run.body().archive_due_ms, run.body().archive_error.as_deref()),
        (None, Some("it is working"))
    );

    write_down(&db, &taken, outstanding(), now).expect("write");
    let run = run_of(&db, "claude/s");
    assert_eq!(
        (run.body().archive_due_ms, run.body().archive_error.as_deref()),
        (Some(ms(now) + 60_000), Some("still waited on"))
    );

    assert!(turn_ended(&db, "claude/s", ms(now) + 5_000).expect("note"));
    write_down(&db, &taken, outstanding(), now).expect("write");
    assert_eq!(run_of(&db, "claude/s").body().archive_due_ms, Some(ms(now) + 65_000));
}
