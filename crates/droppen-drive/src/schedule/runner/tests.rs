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
    // Three minutes past a time, so the next is seven minutes off and the
    // tick after cannot meet it, whatever the clock says.
    let now = crate::schedule::cron::next_occurrence("*/10 * * * *", SystemTime::now()).expect("a time") + Duration::from_secs(3 * 60);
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

/// The import at startup is followed by [`boot`], so a task the older binary
/// left with no next time gets one before anything is served.
#[test]
fn the_import_gives_an_imported_task_its_next_time() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = store::db(&testing::state(dir.path()).paths);
    let now = SystemTime::now();
    let row = serde_json::json!({"id": "t", "expr": "*/30 * * * *", "enabled": true, "cwd": "/w", "prompt": "check", "nextRunAt": null});
    db.schedules(|s| {
        s.put_legacy(&droppen_instance::db::LegacyRow {
            id: "t".into(),
            payload: row.to_string(),
        })
    })
    .expect("the older binary's row");
    take_in(&db, now).expect("take in");
    assert!(testing::get(&db, "t").row.next_run_ms.is_some_and(|next| next > ms(now)));
}

/// What a tick decided about a schedule is not written over a change that
/// landed meanwhile; the next tick decides about it as it is.
#[test]
fn a_decision_about_a_schedule_changed_meanwhile_is_dropped() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = store::db(&testing::state(dir.path()).paths);
    let now = SystemTime::now();
    stored_due(&db, task("t", "*/10 * * * *", "/w"), now - Duration::from_secs(1));
    let decided = decide_due(&db, now).expect("decide");
    assert_eq!(decided.len(), 1);
    store::update(&db, "t", |stored| {
        stored.set_status(ScheduleStatus::Paused, ms(now));
        Ok::<_, store::Refused>(Some(()))
    })
    .expect("pause it")
    .expect("not refused");
    assert!(take_decided(&db, decided, now).expect("take").is_empty());
    assert_eq!(testing::get(&db, "t").status(), Some(ScheduleStatus::Paused));
    assert!(runs_of(&db, "t").is_empty());
}

/// A schedule whose end went by while the server was down makes nothing
/// up: the time it missed is recorded, and it is over.
#[test]
fn a_schedule_whose_end_went_by_makes_nothing_up() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = store::db(&testing::state(dir.path()).paths);
    let now = SystemTime::now();
    let first = crate::schedule::cron::next_occurrence("*/10 * * * *", now - Duration::from_secs(3 * 3600)).expect("a time");
    let mut stored = task("t", "*/10 * * * *", "/w");
    let body = stored.body_mut();
    body.legacy_start = false;
    body.missed = Some(ScheduleMissed::RunOnce);
    body.expires_at = Some(iso8601(first + Duration::from_secs(3600)));
    stored_due(&db, stored, first);
    assert!(claim_due(&db, now).expect("claim").is_empty());
    let runs = runs_of(&db, "t");
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status, ScheduleRunStatus::SkippedMissed);
    assert_eq!(testing::get(&db, "t").status(), Some(ScheduleStatus::Expired));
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
        crate::schedule::cron::next_occurrence("0 * * * *", base - Duration::from_secs(1)),
        Some(base),
        "on the hour where the server is, moved by the offset"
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

/// A session whose first turn is over before its run is written down still
/// gets that turn's outcome on the run, not `exited` a minute later.
#[tokio::test]
async fn a_first_turn_over_before_its_run_was_written_is_still_noted() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = testing::state(dir.path());
    let db = store::db(&state.paths);
    let now = SystemTime::now();
    for (id, session) in [("ok", "ended-1"), ("bad", "ended-2-failed")] {
        let cwd = dir.path().join(id);
        std::fs::create_dir_all(&cwd).expect("workspace");
        std::fs::write(cwd.join("fake-start-ok"), session).expect("start marker");
        let stored = stored_due(&db, task(id, "0 * * * *", &cwd.to_string_lossy()), now);
        let run = fire(&state, Claim::of(&stored, ScheduleRunTrigger::Timer, now, now).expect("claim"))
            .await
            .expect("run");
        assert_eq!(run.status, ScheduleRunStatus::Started);
    }
    let ok = runs_of(&db, "ok").remove(0);
    assert_eq!(ok.outcome.0, Some(ScheduleRunOutcome::Completed));
    let bad = runs_of(&db, "bad").remove(0);
    assert_eq!(bad.outcome.0, Some(ScheduleRunOutcome::Error));
    assert_eq!(bad.error.0.as_deref(), Some("the fake turn failed"));
}

/// A one-shot that started its session counts it, as a recurring schedule
/// does: it ran once.
#[tokio::test]
async fn a_one_shot_that_started_a_session_counts_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = testing::state(dir.path());
    let db = store::db(&state.paths);
    let cwd = workspace(dir.path(), "once-1");
    let now = SystemTime::now();
    let moment = now - Duration::from_secs(2);
    stored_due(&db, schedule("s", at(moment), testing::start(&cwd, "go"), ScheduleStatus::Active), moment);
    let claims = claim_due(&db, now).expect("claim");
    let run = fire(&state, claims.into_iter().next().expect("a claim")).await.expect("a run");
    assert_eq!(run.status, ScheduleRunStatus::Started);
    let after = testing::get(&db, "s");
    assert_eq!(after.status(), Some(ScheduleStatus::Completed));
    assert_eq!(after.body.expect("body").run_count, 1);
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
        Ok::<_, store::Refused>(Some(()))
    })
    .expect("allow overlap")
    .expect("not refused");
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

/// Nothing asks for a run of a schedule this binary does not know all of and
/// gets one, whoever looked at it before.
#[tokio::test]
async fn a_schedule_with_an_unknown_option_starts_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = testing::state(dir.path());
    let db = store::db(&state.paths);
    let cwd = workspace(dir.path(), "never");
    testing::put(
        &db,
        schedule("s", at(SystemTime::now()), testing::start(&cwd, "go"), ScheduleStatus::Active),
    );
    let mut row = testing::get(&db, "s").row;
    row.payload = row.payload.replacen('{', r#"{"onlyOnPower":true,"#, 1);
    assert!(row.payload.contains("onlyOnPower"), "{}", row.payload);
    assert!(run_now(&state, &Stored::from_row(row)).await.is_none());
    assert!(!Path::new(&cwd).join("fake-start-text").exists(), "no session was started");
    assert!(runs_of(&db, "s").is_empty(), "and none is noted");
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
        let mut gone = Run::new(NewRun {
            id: "gone".into(),
            schedule_id: "t",
            scheduled_ms: fired,
            fired_ms: fired,
            trigger: ScheduleRunTrigger::Timer,
            status: ScheduleRunStatus::Started,
            session_ref: Some("claude/gone".into()),
            error: None,
        });
        gone.set_archive(Some(crate::schedule::model::ScheduleRunArchive::Pending));
        store::put_run(s, &gone)?;
        store::put_run(
            s,
            &Run::new(NewRun {
                id: "new".into(),
                schedule_id: "t",
                scheduled_ms: recent,
                fired_ms: recent,
                trigger: ScheduleRunTrigger::Timer,
                status: ScheduleRunStatus::Started,
                session_ref: Some("claude/new".into()),
                error: None,
            }),
        )
    })
    .expect("runs");
    sweep_exited(&state, &db, now);
    let runs = runs_of(&db, "t");
    let outcome = |id: &str| runs.iter().find(|run| run.run_id == id).and_then(|run| run.outcome.0);
    assert_eq!(outcome("gone"), Some(ScheduleRunOutcome::Exited));
    assert_eq!(outcome("new"), None, "a session still starting is not taken for dead");
    let gone = db
        .schedules_read(|s| s.newest_run_of_session("claude/gone"))
        .expect("read")
        .expect("the run");
    assert_eq!(
        Run::from_row(gone).body().archive_due_ms,
        Some(ms(now) + 60_000),
        "no turn of it is left to end, so it is archived a minute from now"
    );
}

/// A server that starts goes on with the archive a stop cut short, before
/// its first tick.
#[tokio::test]
async fn a_start_goes_on_with_an_archive_a_stop_cut_short() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = testing::state(dir.path());
    let db = store::db(&state.paths);
    testing::put(&db, task("t", "0 9 * * *", "/w"));
    let fired = ms(SystemTime::now()) - 120_000;
    let mut taken = Run::new(NewRun {
        id: "taken".into(),
        schedule_id: "t",
        scheduled_ms: fired,
        fired_ms: fired,
        trigger: ScheduleRunTrigger::Timer,
        status: ScheduleRunStatus::Started,
        session_ref: Some("claude/taken".into()),
        error: None,
    });
    taken.set_archive(Some(crate::schedule::model::ScheduleRunArchive::Pending));
    db.schedules(|s| store::put_run(s, &taken)).expect("the run");
    store::finish_first_turn(&db, "claude/taken", ScheduleRunOutcome::Completed, None, fired).expect("its turn's end");

    spawn(&state).await;
    let row = db
        .schedules_read(|s| s.newest_run_of_session("claude/taken"))
        .expect("read")
        .expect("the run");
    assert!(Run::from_row(row).body().archive_due_ms.is_some_and(|due| due > ms(SystemTime::now())));
    state.cancel.cancel();
}

#[test]
fn the_alert_budget_is_spent_and_then_refilled() {
    // A fresh window: the static is process-global, so the test starts far
    // enough back that anything an earlier test left has aged out.
    let base = Instant::now();
    {
        let mut recent = RECENT_ALERTS.0.lock().expect("limiter");
        recent.clear();
    }
    for _ in 0..ALERT_BURST {
        assert!(RECENT_ALERTS.take(base));
    }
    assert!(
        !RECENT_ALERTS.take(base),
        "a schedule failing every minute is not a notification a minute"
    );
    assert!(
        RECENT_ALERTS.take(base + ALERT_WINDOW + Duration::from_secs(1)),
        "the window rolls forward"
    );
}

/// Whoever changes a schedule takes from a budget. A thread that panicked with
/// it in hand does not make each of them panic after it.
#[test]
fn a_budget_outlives_whoever_panics_with_it() {
    let (budget, now) = (Budget::new(), Instant::now());
    assert!(budget.take(now));
    let ended = std::thread::scope(|scope| {
        let holds = scope.spawn(|| {
            let _recent = budget.0.lock().expect("nobody has panicked yet");
            panic!("with the budget in hand");
        });
        holds.join()
    });
    assert!(ended.is_err() && budget.0.is_poisoned());
    assert!(budget.take(now), "one more");
    assert_eq!(budget.spent(), 2, "and what was spent still counts");
}
