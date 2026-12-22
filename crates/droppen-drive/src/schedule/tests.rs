use std::time::Duration;

use super::testing::{self, paths, schedule, task};
use super::*;
use droppen_base::time::parse_iso;
use droppen_instance::db::Db;

#[test]
fn a_blank_patch_clears_a_flag_and_an_absent_one_leaves_it() {
    let current = Nullable(Some("opus".to_string()));
    assert_eq!(patched_flag(&current, None), current, "absent leaves it alone");
    assert_eq!(patched_flag(&current, Some("   ")), Nullable(None), "blank clears it");
    assert_eq!(patched_flag(&current, Some(" sonnet ")), Nullable(Some("sonnet".into())));
}

#[test]
fn a_blank_flag_means_the_same_thing_on_both_routes() {
    // Create hands `flag` straight to the validator; update goes through
    // `patched_flag` first. Both have to fold blank to "no value", or
    // `{"model": ""}` is a 400 on one route and a clear on the other.
    assert_eq!(flag(Some("")), None);
    assert_eq!(flag(Some("   ")), None);
    assert_eq!(flag(None), None);
    assert_eq!(flag(Some(" opus ")), Some("opus".to_string()));
}

#[test]
fn a_name_is_trimmed_capped_and_defaulted() {
    assert_eq!(sanitize_name(Some("  nightly  "), "task 1"), "nightly");
    assert_eq!(sanitize_name(Some("   "), "task 1"), "task 1");
    assert_eq!(sanitize_name(None, "task 3"), "task 3");
    assert_eq!(sanitize_name(Some(&"x".repeat(MAX_NAME + 40)), "task 1").chars().count(), MAX_NAME);
}

#[test]
fn a_stored_stamp_round_trips_through_the_parser() {
    let now = SystemTime::now();
    let parsed = parse_iso(&iso8601(now)).expect("parse");
    let drift = parsed.duration_since(now).or_else(|_| now.duration_since(parsed)).expect("either way");
    assert!(drift.as_millis() <= 1, "iso8601 keeps milliseconds, so the round trip is exact");
    assert_eq!(parse_iso("yesterday"), None);
}

#[test]
fn rescheduling_an_active_schedule_puts_its_next_run_ahead_and_a_paused_one_nowhere() {
    let now = SystemTime::now();
    let mut active = task("a", "*/5 * * * *", "/tmp");
    reschedule(&mut active, now);
    let next = active.row.next_run_ms.map(store::time_of).expect("a time");
    assert!(next > now);

    let mut paused = task("b", "*/5 * * * *", "/tmp");
    paused.row.next_run_ms = Some(ms(now));
    paused.set_status(ScheduleStatus::Paused, ms(now));
    reschedule(&mut paused, now);
    assert_eq!(paused.row.next_run_ms, None, "a schedule switched off keeps no time it will not honour");
}

#[test]
fn an_expression_that_stopped_parsing_is_said_once() {
    let now = SystemTime::now();
    let mut stored = task("a", "not a cron", "/tmp");
    reschedule(&mut stored, now);
    assert_eq!(stored.row.next_run_ms, None);
    let problem = stored.body.as_ref().and_then(|body| body.problem.clone()).expect("the problem is said");
    let said_at = stored.body.as_ref().and_then(|body| body.problem_at.clone());
    reschedule(&mut stored, now + Duration::from_secs(60));
    assert_eq!(stored.body.as_ref().and_then(|body| body.problem.clone()), Some(problem));
    assert_eq!(
        stored.body.as_ref().and_then(|body| body.problem_at.clone()),
        said_at,
        "saying it again every tick would rewrite the row all day"
    );
}

#[test]
fn a_schedule_whose_next_time_is_past_its_end_expires() {
    let now = SystemTime::now();
    let mut stored = task("a", "0 9 * * *", "/tmp");
    // A second before its next time, whatever the clock says now.
    let next = crate::schedule::cron::next_occurrence("0 9 * * *", now).expect("a next time");
    stored.body_mut().expires_at = Some(iso8601(next - Duration::from_secs(1)));
    reschedule(&mut stored, now);
    assert_eq!(stored.status(), Some(ScheduleStatus::Expired));
    assert_eq!(stored.row.next_run_ms, None);
    assert!(stored.row.finished_ms.is_some(), "when it finished is what its removal counts from");
}

#[test]
fn switching_a_finished_schedule_on_starts_it_over() {
    let now = ms(SystemTime::now());
    let mut stored = task("a", "0 9 * * *", "/tmp");
    stored.body_mut().run_count = 3;
    stored.set_status(ScheduleStatus::Completed, now);
    assert!(switch(&mut stored, true, now));
    assert_eq!(stored.status(), Some(ScheduleStatus::Active));
    assert_eq!(stored.body.as_ref().map(|body| body.run_count), Some(0));
    assert_eq!(stored.row.finished_ms, None);
    assert!(!switch(&mut stored, true, now), "switching on what is on changes nothing");
    assert!(switch(&mut stored, false, now));
    assert_eq!(stored.status(), Some(ScheduleStatus::Paused));
    let mut done = task("b", "0 9 * * *", "/tmp");
    done.set_status(ScheduleStatus::Expired, now);
    assert!(!switch(&mut done, false, now), "a finished schedule is not paused");
}

/// What a restart is, from the store's point of view.
#[tokio::test]
async fn a_schedule_survives_the_database_being_reopened() {
    let (_dir, paths) = paths();
    testing::put(&store::db(&paths), task("a", "0 9 * * *", "/tmp"));

    let reopened = Db::open(paths.instance_db());
    let stored: String = reopened
        .read(|conn| conn.query_row("SELECT id FROM schedules", [], |row| row.get(0)))
        .expect("the row is there for anyone who opens the file");
    assert_eq!(stored, "a");
}

/// The elision the runner's five-second tick takes: a change that decides
/// there is nothing to do must not write, seventeen thousand times a day.
#[tokio::test]
async fn an_update_that_changes_nothing_does_not_write() {
    let (_dir, paths) = paths();
    let db = store::db(&paths);
    testing::put(&db, task("a", "0 9 * * *", "/tmp"));
    let changes_before: i64 = db
        .read(|conn| conn.query_row("SELECT total_changes()", [], |row| row.get(0)))
        .expect("total_changes");

    let outcome = store::update(&db, "a", |_| Ok::<_, store::Refused>(None::<()>))
        .expect("update")
        .expect("not refused");
    assert!(outcome.is_none());

    let changes_after: i64 = db
        .read(|conn| conn.query_row("SELECT total_changes()", [], |row| row.get(0)))
        .expect("total_changes");
    assert_eq!(changes_before, changes_after, "an idle change must not touch a row");
}

/// A save writes the database and nothing else: no plaintext copy of the
/// user's prompts and source paths beside it, and the database itself
/// unreadable to anyone else.
#[tokio::test]
#[cfg(unix)]
async fn a_save_writes_no_file_and_leaves_the_store_unreadable() {
    use std::os::unix::fs::PermissionsExt;

    let (_dir, paths) = paths();
    // Pin the umask so this asserts on what the code did rather than on
    // whatever the machine running the tests happens to default to.
    // SAFETY: `umask` is always safe to call; the previous value is restored.
    let previous = unsafe { libc::umask(0o022) };
    let result = store::insert(&store::db(&paths), task("a", "0 9 * * *", "/tmp"), |_| "nightly".into());
    // SAFETY: as above.
    unsafe { libc::umask(previous) };
    result.expect("write").expect("stored");

    assert!(
        !paths.instance_dir().join("scheduled-tasks.json").exists(),
        "no task list is written out beside the database"
    );
    let mode = std::fs::metadata(paths.instance_db()).expect("stat").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}

#[tokio::test]
async fn the_task_list_shows_what_the_task_routes_can_draw() {
    let (_dir, paths) = paths();
    let db = store::db(&paths);
    testing::put(&db, task("a", "0 9 * * *", "/tmp"));
    let at = ScheduleTrigger::At(iso8601(SystemTime::now() + Duration::from_secs(3600)));
    testing::put(&db, schedule("one-shot", at, testing::start("/tmp", "remind me"), ScheduleStatus::Active));
    testing::put(
        &db,
        schedule(
            "new-cron",
            ScheduleTrigger::Cron("0 10 * * *".into()),
            testing::start("/tmp", "x"),
            ScheduleStatus::Paused,
        ),
    );

    let tasks = read_tasks(&paths).await;
    assert_eq!(
        tasks.iter().map(|task| task.id.as_str()).collect::<Vec<_>>(),
        ["a", "new-cron"],
        "a one-shot is not a cron task"
    );
    assert_eq!(tasks[0].expr, "0 9 * * *");
    assert!(tasks[0].enabled);
    assert!(!tasks[1].enabled, "a paused schedule is a disabled task");
}
