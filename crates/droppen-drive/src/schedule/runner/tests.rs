use std::path::Path;
use std::time::{Duration, SystemTime};

use super::*;
use crate::schedule::model::{ScheduleMissed, ScheduleRunOutcome};
use crate::schedule::testing::{self, schedule, task};
use droppen_base::time::iso8601;
use droppen_http::openapi_ext::Nullable;

fn at(time: SystemTime) -> ScheduleTrigger {
    ScheduleTrigger::At(iso8601(time))
}

/// A schedule stored as due at `next`.
fn stored_due(db: &Db, mut stored: Stored, next: SystemTime) -> Stored {
    stored.row.next_run_ms = Some(ms(next));
    testing::put(db, stored)
}

/// A workspace the fake provider starts sessions in, answering with `id`.
fn workspace(dir: &Path, id: &str) -> String {
    let cwd = dir.join("workspace");
    std::fs::create_dir_all(&cwd).expect("workspace");
    std::fs::write(cwd.join("fake-start-ok"), id).expect("start marker");
    cwd.to_string_lossy().into_owned()
}

fn runs_of(db: &Db, id: &str) -> Vec<ScheduleRun> {
    store::runs(db, id, None, 100).expect("runs")
}

#[test]
fn a_one_shot_on_time_is_claimed_once_and_completed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = store::db(&testing::state(dir.path()).paths);
    let now = SystemTime::now();
    stored_due(
        &db,
        schedule("s", at(now - Duration::from_secs(2)), testing::start("/w", "go"), ScheduleStatus::Active),
        now - Duration::from_secs(2),
    );

    let claims = claim_due(&db, now).expect("claim");
    assert_eq!(claims.len(), 1);
    assert_eq!(claims[0].trigger, ScheduleRunTrigger::Timer);
    let stored = testing::get(&db, "s");
    assert_eq!(
        stored.status(),
        Some(ScheduleStatus::Completed),
        "done before it fires, so a crash cannot fire it twice"
    );
    assert_eq!(stored.row.next_run_ms, None);
    assert!(claim_due(&db, now).expect("claim").is_empty());
}

/// A one-shot whose moment went by while the server was down runs once when
/// it is back within a day, saying how late; one more than a day late, or
/// one that asked not to be made up, is recorded as missed and done.
#[test]
fn a_missed_one_shot_is_made_up_within_a_day_and_not_otherwise() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = store::db(&testing::state(dir.path()).paths);
    let now = SystemTime::now();
    let three_hours = now - Duration::from_secs(3 * 3600);
    let two_days = now - Duration::from_secs(48 * 3600);
    stored_due(
        &db,
        schedule("late", at(three_hours), testing::start("/w", "go"), ScheduleStatus::Active),
        three_hours,
    );
    stored_due(
        &db,
        schedule("too-late", at(two_days), testing::start("/w", "go"), ScheduleStatus::Active),
        two_days,
    );
    let mut skip = schedule("skip", at(three_hours), testing::start("/w", "go"), ScheduleStatus::Active);
    skip.body_mut().missed = Some(ScheduleMissed::Skip);
    stored_due(&db, skip, three_hours);

    let claims = claim_due(&db, now).expect("claim");
    assert_eq!(claims.len(), 1);
    assert_eq!((claims[0].schedule_id.as_str(), claims[0].trigger), ("late", ScheduleRunTrigger::CatchUp));
    assert_eq!(claims[0].scheduled_ms, ms(three_hours));
    for id in ["too-late", "skip"] {
        let runs = runs_of(&db, id);
        assert_eq!(runs.len(), 1, "{id}");
        assert_eq!(runs[0].status, ScheduleRunStatus::SkippedMissed, "{id}");
        assert_eq!(testing::get(&db, id).status(), Some(ScheduleStatus::Completed), "{id}");
    }
}

/// A recurring schedule does not make up its missed times by default: the
/// miss is recorded once and the next time is ahead.
#[test]
fn a_missed_recurring_time_is_recorded_and_not_made_up() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = store::db(&testing::state(dir.path()).paths);
    let now = SystemTime::now();
    stored_due(&db, task("t", "*/10 * * * *", "/w"), now - Duration::from_secs(3 * 3600));
    assert!(claim_due(&db, now).expect("claim").is_empty());
    let runs = runs_of(&db, "t");
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status, ScheduleRunStatus::SkippedMissed);
    let next = testing::get(&db, "t").row.next_run_ms.expect("a next time");
    assert!(next > ms(now));
}

/// A server back within the grace of a time still runs it, and runs it once:
/// the next time is written down by the claim, so the tick after takes
/// nothing.
#[test]
fn a_time_that_came_during_a_short_restart_runs_once() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = store::db(&testing::state(dir.path()).paths);
    let now = SystemTime::now();
    stored_due(&db, task("t", "*/10 * * * *", "/w"), now - Duration::from_secs(4 * 60));
    boot(&db, now);
    let claims = claim_due(&db, now).expect("claim");
    assert_eq!(claims.len(), 1);
    assert_eq!(claims[0].trigger, ScheduleRunTrigger::Timer);
    assert!(claim_due(&db, now).expect("claim").is_empty(), "not twice");
    assert!(
        claim_due(&db, now + Duration::from_secs(5)).expect("claim").is_empty(),
        "nor on the next tick"
    );
}

#[test]
fn boot_gives_an_unscheduled_schedule_a_time_and_leaves_a_scheduled_one_alone() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = store::db(&testing::state(dir.path()).paths);
    let now = SystemTime::now();
    testing::put(&db, task("unscheduled", "0 9 * * *", "/w"));
    let long_ago = now - Duration::from_secs(3600);
    stored_due(&db, task("scheduled", "0 9 * * *", "/w"), long_ago);
    boot(&db, now);
    assert!(testing::get(&db, "unscheduled").row.next_run_ms.is_some_and(|next| next > ms(now)));
    assert_eq!(
        testing::get(&db, "scheduled").row.next_run_ms,
        Some(ms(long_ago)),
        "the first tick decides about it"
    );
}

#[test]
fn a_jittered_schedule_runs_after_its_time_by_its_own_offset() {
    let now = SystemTime::now();
    let mut stored = task("3f2a9c10-0000-4000-8000-000000000000", "0 * * * *", "/w");
    stored.body_mut().jitter_seconds = 900;
    crate::schedule::reschedule(&mut stored, now);
    let next = store::time_of(stored.row.next_run_ms.expect("a time"));
    let offset = timing::jitter_offset(stored.id(), 900);
    assert_eq!(offset, Duration::from_secs(u64::from(0x3f2a_9c10_u32 % 901)));
    let base = next - offset;
    assert_eq!(
        base.duration_since(SystemTime::UNIX_EPOCH).expect("epoch").as_secs() % 3600,
        0,
        "on the hour, moved by the offset"
    );
    assert!(next > now);
}

/// The last run a `maxRuns` allows holds the next time back until it says
/// whether it started anything: started, the schedule is done; failed, it is
/// rescheduled and keeps its count.
#[test]
fn the_last_allowed_run_completes_a_schedule_only_when_it_starts_something() {
    let now = SystemTime::now();
    let mut stored = task("t", "*/5 * * * *", "/w");
    stored.body_mut().max_runs = Some(2);
    stored.body_mut().run_count = 1;
    advance(&mut stored, now);
    assert_eq!(stored.row.next_run_ms, None, "nothing after the last allowed run");

    let mut failed = stored.clone();
    settle(&mut failed, ScheduleRunStatus::Failed, now);
    assert_eq!(failed.status(), Some(ScheduleStatus::Active));
    assert!(
        failed.row.next_run_ms.is_some(),
        "a run that started nothing does not use up the schedule"
    );
    assert_eq!(failed.body.as_ref().map(|body| body.run_count), Some(1));

    settle(&mut stored, ScheduleRunStatus::Started, now);
    assert_eq!(stored.status(), Some(ScheduleStatus::Completed));
    assert_eq!(stored.body.as_ref().map(|body| body.run_count), Some(2));
}

/// A task from the scheduled-task routes starts exactly as those tasks did:
/// its prompt as written and its flags as set; and it records its run, with
/// the session, on the row an older binary reads too.
#[tokio::test]
async fn a_task_fires_as_it_always_did_and_records_its_run() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = testing::state(dir.path());
    let db = store::db(&state.paths);
    let cwd = workspace(dir.path(), "scheduled-1");
    let mut stored = task("t", "0 * * * *", &cwd);
    let Some(ScheduleAction::StartSession(mut action)) = stored.action() else {
        panic!("a start")
    };
    action.model = Nullable(Some("claude-opus-4-6".into()));
    action.effort = Nullable(Some("high".into()));
    action.permission = Nullable(Some("bypassPermissions".into()));
    stored.body_mut().set_action(&ScheduleAction::StartSession(action));
    let now = SystemTime::now();
    let stored = stored_due(&db, stored, now - Duration::from_secs(1));
    let claim = Claim::of(&stored, ScheduleRunTrigger::Timer, now, now).expect("a claim");

    let run = fire(&state, claim).await.expect("a run");
    assert_eq!(run.status, ScheduleRunStatus::Started);
    assert_eq!(run.session_ref.0.as_deref(), Some("claude/scheduled-1"));
    assert_eq!(
        std::fs::read_to_string(Path::new(&cwd).join("fake-start-text")).expect("prompt"),
        "review the diff",
        "as written"
    );
    // #563: the session has the task's configured mode as its own.
    let row = state.drive.composer.session(Source::Claude, "scheduled-1").expect("the session's row");
    assert_eq!(row.model.as_deref(), Some("claude-opus-4-6"));
    assert_eq!(row.effort.as_deref(), Some("high"));
    assert_eq!(row.permission.as_deref(), Some("bypassPermissions"));
    assert!(state.drive.composer.read().await.defaults.is_empty(), "and it is not a source default");

    let tasks = crate::schedule::legacy::tasks(&db).expect("tasks");
    assert_eq!(tasks[0].last_session_id.0.as_deref(), Some("scheduled-1"));
    assert_eq!(tasks[0].last_status.0, Some(crate::schedule::TaskStatus::Ok));
}

/// A task's unset flags are left to the CLI, as they always were.
#[tokio::test]
async fn a_task_leaves_its_unset_flags_to_the_cli() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = testing::state(dir.path());
    let db = store::db(&state.paths);
    let cwd = workspace(dir.path(), "plain-1");
    let now = SystemTime::now();
    let stored = stored_due(&db, task("t", "0 * * * *", &cwd), now);
    fire(&state, Claim::of(&stored, ScheduleRunTrigger::Timer, now, now).expect("claim"))
        .await
        .expect("run");
    let flags: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(Path::new(&cwd).join("fake-start-flags")).expect("flags")).expect("json");
    assert_eq!(flags, serde_json::json!({"model": null, "effort": null, "permission": null}));
}

/// Any other schedule's prompt arrives in its envelope: the schedule, the
/// run, how it came about and how late it is.
#[tokio::test]
async fn a_schedule_prompt_arrives_in_its_envelope_with_how_late_it_is() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = testing::state(dir.path());
    let db = store::db(&state.paths);
    let cwd = workspace(dir.path(), "late-1");
    let now = SystemTime::now();
    let three_hours = now - Duration::from_secs(3 * 3600);
    let stored = stored_due(
        &db,
        schedule("s", at(three_hours), testing::start(&cwd, "the soak is over"), ScheduleStatus::Active),
        three_hours,
    );
    let claims = claim_due(&db, now).expect("claim");
    assert_eq!(claims.len(), 1);
    let run = fire(&state, claims.into_iter().next().expect("a claim")).await.expect("a run");
    assert_eq!(run.trigger, ScheduleRunTrigger::CatchUp);
    let prompt = std::fs::read_to_string(Path::new(&cwd).join("fake-start-text")).expect("prompt");
    assert!(
        prompt.starts_with("<cross-session-message from=\"droppen\" from-name=\"Droppen\" kind=\"schedule\""),
        "{prompt}"
    );
    assert!(prompt.contains(&format!(" schedule=\"{}\"", stored.id())));
    assert!(prompt.contains(&format!(" run=\"{}\"", run.run_id)));
    assert!(prompt.contains(" trigger=\"catch_up\""));
    assert!(prompt.contains(" late-by=\"10800s\""), "{prompt}");
    assert!(prompt.contains("\n\nthe soak is over\n"));
}

#[tokio::test]
async fn a_schedule_whose_previous_session_is_busy_skips_and_says_so() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = testing::state(dir.path());
    let db = store::db(&state.paths);
    let cwd = workspace(dir.path(), "busy-1");
    let now = SystemTime::now();
    let stored = stored_due(&db, task("t", "* * * * *", &cwd), now);
    let first = fire(&state, Claim::of(&stored, ScheduleRunTrigger::Timer, now, now).expect("claim"))
        .await
        .expect("run");
    assert_eq!(first.status, ScheduleRunStatus::Started);

    let second = fire(&state, Claim::of(&stored, ScheduleRunTrigger::Timer, now, now).expect("claim"))
        .await
        .expect("run");
    assert_eq!(second.status, ScheduleRunStatus::SkippedBusy);
    assert_eq!(runs_of(&db, "t").len(), 2);

    store::update(&db, "t", |stored| {
        stored.body_mut().overlap = Some(ScheduleOverlap::Allow);
        Some(())
    })
    .expect("allow overlap");
    let stored = testing::get(&db, "t");
    let third = fire(&state, Claim::of(&stored, ScheduleRunTrigger::Timer, now, now).expect("claim"))
        .await
        .expect("run");
    assert_eq!(third.status, ScheduleRunStatus::Started, "`overlap: allow` starts beside it");
}

#[tokio::test]
async fn a_run_whose_directory_is_gone_fails_and_says_why() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = testing::state(dir.path());
    let db = store::db(&state.paths);
    let gone = dir.path().join("gone").to_string_lossy().into_owned();
    let now = SystemTime::now();
    let stored = stored_due(&db, task("t", "* * * * *", &gone), now);
    let run = fire(&state, Claim::of(&stored, ScheduleRunTrigger::Timer, now, now).expect("claim"))
        .await
        .expect("run");
    assert_eq!(run.status, ScheduleRunStatus::Failed);
    assert!(run.error.0.as_deref().is_some_and(|why| why.contains("working directory is gone")));
    assert_eq!(testing::get(&db, "t").body.expect("body").run_count, 0);
}

/// Running a schedule by hand leaves its next time and its count alone, and
/// a one-shot run by hand is still to come.
#[tokio::test]
async fn a_manual_run_moves_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = testing::state(dir.path());
    let db = store::db(&state.paths);
    let cwd = workspace(dir.path(), "manual-1");
    let later = SystemTime::now() + Duration::from_secs(3600);
    let stored = stored_due(&db, schedule("s", at(later), testing::start(&cwd, "go"), ScheduleStatus::Active), later);
    let run = run_now(&state, &stored).await.expect("a run");
    assert_eq!((run.trigger, run.status), (ScheduleRunTrigger::Manual, ScheduleRunStatus::Started));
    let after = testing::get(&db, "s");
    assert_eq!(after.status(), Some(ScheduleStatus::Active));
    assert_eq!(after.row.next_run_ms, Some(ms(later)));
    assert_eq!(after.body.expect("body").run_count, 0);
}

#[tokio::test]
async fn a_started_session_that_went_away_is_marked_exited() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = testing::state(dir.path());
    let db = store::db(&state.paths);
    testing::put(&db, task("t", "0 9 * * *", "/w"));
    let now = SystemTime::now();
    let fired = ms(now - Duration::from_secs(120));
    let recent = ms(now - Duration::from_secs(5));
    db.schedules(|s| {
        store::put_run(
            s,
            &Run::new(
                "gone".into(),
                "t",
                fired,
                fired,
                ScheduleRunTrigger::Timer,
                ScheduleRunStatus::Started,
                Some("claude/gone".into()),
                None,
            ),
        )?;
        store::put_run(
            s,
            &Run::new(
                "new".into(),
                "t",
                recent,
                recent,
                ScheduleRunTrigger::Timer,
                ScheduleRunStatus::Started,
                Some("claude/new".into()),
                None,
            ),
        )
    })
    .expect("runs");
    sweep_exited(&state, &db, now);
    let runs = runs_of(&db, "t");
    let outcome = |id: &str| runs.iter().find(|run| run.run_id == id).and_then(|run| run.outcome.0);
    assert_eq!(outcome("gone"), Some(ScheduleRunOutcome::Exited));
    assert_eq!(outcome("new"), None, "a session still starting is not taken for dead");
}

#[test]
fn the_alert_budget_is_spent_and_then_refilled() {
    // A fresh window: the static is process-global, so the test starts far
    // enough back that anything an earlier test left has aged out.
    let base = Instant::now();
    {
        let mut recent = RECENT_ALERTS.lock().expect("limiter");
        recent.clear();
    }
    for _ in 0..ALERT_BURST {
        assert!(take_alert_slot(base));
    }
    assert!(!take_alert_slot(base), "a schedule failing every minute is not a notification a minute");
    assert!(take_alert_slot(base + ALERT_WINDOW + Duration::from_secs(1)), "the window rolls forward");
}
