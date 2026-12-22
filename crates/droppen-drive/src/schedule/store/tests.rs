use std::time::{Duration, SystemTime};

use super::*;
use crate::schedule::testing::{self, paths, schedule, task};

fn at(offset: Duration) -> ScheduleTrigger {
    ScheduleTrigger::At(iso8601(SystemTime::now() + offset))
}

/// A newer binary's schedule — an action this one has never heard of — is
/// kept exactly as it is: not listed, not changed, not written back, and
/// still removable by id.
#[test]
fn a_schedule_this_binary_cannot_read_is_left_alone() {
    let (_dir, paths) = paths();
    let db = db(&paths);
    let payload = r#"{"name":"later","trigger":{"cron":"* * * * *"},"action":{"kind":"send_message","target":"claude/abc","message":"hi"},"approval":"needed"}"#;
    db.schedules(|s| {
        s.put(&ScheduleRow {
            id: "newer".into(),
            state: "active".into(),
            next_run_ms: Some(0),
            action_kind: "send_message".into(),
            target_ref: Some("claude/abc".into()),
            created_ms: 0,
            updated_ms: 0,
            finished_ms: None,
            payload: payload.into(),
        })
    })
    .expect("seed");

    assert!(list(&db).expect("list").is_empty(), "not listed");
    assert_eq!(
        update(&db, "newer", |_| Ok::<_, Refused>(Some(()))).expect("update"),
        Ok(None),
        "not changed"
    );
    let row = db.schedules_read(|s| s.get("newer")).expect("read").expect("still there");
    assert_eq!(row.payload, payload, "not rewritten");
    assert!(delete(&db, "newer").expect("delete"), "but it can be removed");
}

#[test]
fn a_known_schedule_reads_back_on_the_wire() {
    let (_dir, paths) = paths();
    let db = db(&paths);
    let mut stored = schedule("a", at(Duration::from_secs(3600)), testing::start("/w", "remind"), ScheduleStatus::Active);
    stored.row.next_run_ms = Some(1_000);
    testing::put(&db, stored);
    let listed = list(&db).expect("list");
    assert_eq!(listed.len(), 1);
    let schedule = &listed[0];
    assert_eq!(schedule.id, "a");
    assert_eq!(schedule.state, ScheduleStatus::Active);
    assert!(matches!(schedule.trigger, ScheduleTrigger::At(_)));
    assert_eq!(schedule.next_run_at.0.as_deref(), Some("1970-01-01T00:00:01.000Z"));
    assert_eq!(schedule.missed, crate::schedule::model::ScheduleMissed::RunOnce);
    assert!(!schedule.legacy_start);
    assert_eq!(schedule.last_run, Nullable(None));
}

/// The cap counts what can still run: a completed or expired schedule does
/// not hold a place, or a one-shot a week fills the instance in four years
/// and fifteen a week in three months.
#[test]
fn only_unfinished_schedules_count_against_the_limit() {
    let (_dir, paths) = paths();
    let db = db(&paths);
    for n in 0..MAX_SCHEDULES {
        let stored = task(&format!("t{n}"), "0 9 * * *", "/w");
        assert!(insert(&db, stored, |count| format!("task {}", count + 1)).expect("write").is_ok());
    }
    let refused = insert(&db, task("one-more", "0 9 * * *", "/w"), |_| "x".into()).expect("write");
    assert_eq!(refused.err(), Some(Refused::Full));

    update(&db, "t0", |stored| {
        stored.set_status(ScheduleStatus::Completed, 5);
        Ok::<_, Refused>(Some(()))
    })
    .expect("complete one")
    .expect("not refused");
    update(&db, "t1", |stored| {
        stored.set_status(ScheduleStatus::Expired, 5);
        Ok::<_, Refused>(Some(()))
    })
    .expect("expire one")
    .expect("not refused");
    for id in ["after-1", "after-2"] {
        assert!(insert(&db, task(id, "0 9 * * *", "/w"), |_| id.into()).expect("write").is_ok(), "{id}");
    }
    assert_eq!(
        insert(&db, task("after-3", "0 9 * * *", "/w"), |_| "x".into()).expect("write").err(),
        Some(Refused::Full)
    );

    // Bringing a finished one back takes a place as well, and a full
    // instance has none; a change that leaves it finished is fine.
    let revive = |stored: &mut Stored| {
        stored.set_status(ScheduleStatus::Active, 6);
        Ok::<_, Refused>(Some(()))
    };
    assert_eq!(update(&db, "t0", revive).expect("write"), Err(Refused::Full));
    assert_eq!(get(&db, "t0").expect("read").expect("there").status(), Some(ScheduleStatus::Completed));
    let rename = |stored: &mut Stored| {
        stored.body_mut().name = "renamed".into();
        Ok::<_, Refused>(Some(()))
    };
    assert_eq!(update(&db, "t1", rename).expect("write"), Ok(Some(())));
    assert!(delete(&db, "after-1").expect("delete"));
    assert_eq!(update(&db, "t0", revive).expect("write"), Ok(Some(())), "a place came free");
}

#[test]
fn a_new_schedule_is_named_by_how_many_there_are() {
    let (_dir, paths) = paths();
    let db = db(&paths);
    let first = insert(&db, task("a", "0 9 * * *", "/w"), |count| format!("task {}", count + 1))
        .expect("write")
        .expect("stored");
    let second = insert(&db, task("b", "0 9 * * *", "/w"), |count| format!("task {}", count + 1))
        .expect("write")
        .expect("stored");
    assert_eq!(first.body.as_ref().map(|body| body.name.as_str()), Some("task 1"));
    assert_eq!(second.body.as_ref().map(|body| body.name.as_str()), Some("task 2"));
}

/// A schedule that completed or expired is removed, with its runs, ninety
/// days after it finished; a recent one stays, and so does one still active.
#[test]
fn a_long_finished_schedule_is_removed_with_its_runs() {
    let (_dir, paths) = paths();
    let db = db(&paths);
    let now = SystemTime::now();
    // Ninety days, written out, so that changing the constant turns this red.
    let long_ago = ms(now - Duration::from_secs(90 * 24 * 3600 + 60));
    let recently = ms(now - Duration::from_secs(89 * 24 * 3600));
    let mut old = schedule("old", at(Duration::from_secs(60)), testing::start("/w", "x"), ScheduleStatus::Active);
    old.set_status(ScheduleStatus::Completed, long_ago);
    testing::put(&db, old);
    let mut expired = task("expired", "0 9 * * *", "/w");
    expired.set_status(ScheduleStatus::Expired, long_ago);
    testing::put(&db, expired);
    let mut recent = schedule("recent", at(Duration::from_secs(60)), testing::start("/w", "x"), ScheduleStatus::Active);
    recent.set_status(ScheduleStatus::Completed, recently);
    testing::put(&db, recent);
    testing::put(&db, task("live", "0 9 * * *", "/w"));
    db.schedules(|s| {
        for id in ["old", "recent", "live"] {
            put_run(
                s,
                &Run::new(NewRun {
                    id: format!("run-{id}"),
                    schedule_id: id,
                    scheduled_ms: recently,
                    fired_ms: recently,
                    trigger: ScheduleRunTrigger::Timer,
                    status: ScheduleRunStatus::Started,
                    session_ref: None,
                    error: None,
                }),
            )?;
        }
        Ok(())
    })
    .expect("runs");

    assert_eq!(prune(&db, now).expect("prune"), (0, 2));
    let left: Vec<String> = db.schedules_read(|s| Ok(s.all()?.into_iter().map(|row| row.id).collect())).expect("read");
    assert_eq!(left, ["recent", "live"]);
    assert!(runs(&db, "old", None, 10).expect("runs").is_empty(), "its runs went with it");
    assert_eq!(runs(&db, "recent", None, 10).expect("runs").len(), 1);
}

#[test]
fn a_run_older_than_ninety_days_is_removed() {
    let (_dir, paths) = paths();
    let db = db(&paths);
    let now = SystemTime::now();
    testing::put(&db, task("a", "0 9 * * *", "/w"));
    let old = ms(now - Duration::from_secs(90 * 24 * 3600 + 1));
    let new = ms(now - Duration::from_secs(89 * 24 * 3600));
    db.schedules(|s| {
        put_run(
            s,
            &Run::new(NewRun {
                id: "old".into(),
                schedule_id: "a",
                scheduled_ms: old,
                fired_ms: old,
                trigger: ScheduleRunTrigger::Timer,
                status: ScheduleRunStatus::SkippedMissed,
                session_ref: None,
                error: None,
            }),
        )?;
        put_run(
            s,
            &Run::new(NewRun {
                id: "new".into(),
                schedule_id: "a",
                scheduled_ms: new,
                fired_ms: new,
                trigger: ScheduleRunTrigger::Timer,
                status: ScheduleRunStatus::SkippedMissed,
                session_ref: None,
                error: None,
            }),
        )
    })
    .expect("runs");
    assert_eq!(prune(&db, now).expect("prune"), (1, 0));
    let left = runs(&db, "a", None, 10).expect("runs");
    assert_eq!(left.iter().map(|run| run.run_id.as_str()).collect::<Vec<_>>(), ["new"]);
}

#[test]
fn a_run_reads_back_with_its_lateness_and_its_first_turn() {
    let (_dir, paths) = paths();
    let db = db(&paths);
    testing::put(&db, task("a", "0 9 * * *", "/w"));
    let run = Run::new(NewRun {
        id: "r".into(),
        schedule_id: "a",
        scheduled_ms: 1_000,
        fired_ms: 4_000,
        trigger: ScheduleRunTrigger::CatchUp,
        status: ScheduleRunStatus::Started,
        session_ref: Some("claude/s".into()),
        error: None,
    });
    db.schedules(|s| put_run(s, &run)).expect("write");
    assert!(finish_first_turn(&db, "claude/s", ScheduleRunOutcome::Completed, None, 9_000).expect("finish"));
    assert!(
        !finish_first_turn(&db, "claude/s", ScheduleRunOutcome::Error, Some("later".into()), 10_000).expect("finish"),
        "the second turn is not the first"
    );

    let read = runs(&db, "a", None, 10).expect("runs");
    let run = &read[0];
    assert_eq!(run.trigger, ScheduleRunTrigger::CatchUp);
    assert_eq!(run.late_by_ms, 3_000);
    assert_eq!(run.outcome.0, Some(ScheduleRunOutcome::Completed));
    assert_eq!(run.duration_ms.0, Some(5_000));
    assert_eq!(run.error.0, None);
    assert_eq!(run.session_ref.0.as_deref(), Some("claude/s"));
}

#[test]
fn runs_page_back_newest_first() {
    let (_dir, paths) = paths();
    let db = db(&paths);
    testing::put(&db, task("a", "0 9 * * *", "/w"));
    db.schedules(|s| {
        for n in 1..=5 {
            put_run(
                s,
                &Run::new(NewRun {
                    id: format!("r{n}"),
                    schedule_id: "a",
                    scheduled_ms: n * 1_000,
                    fired_ms: n * 1_000,
                    trigger: ScheduleRunTrigger::Timer,
                    status: ScheduleRunStatus::SkippedBusy,
                    session_ref: None,
                    error: None,
                }),
            )?;
        }
        Ok(())
    })
    .expect("runs");
    let page = runs(&db, "a", None, 2).expect("runs");
    assert_eq!(page.iter().map(|run| run.run_id.as_str()).collect::<Vec<_>>(), ["r5", "r4"]);
    let back = runs(&db, "a", Some(4_000), 2).expect("runs");
    assert_eq!(back.iter().map(|run| run.run_id.as_str()).collect::<Vec<_>>(), ["r3", "r2"]);
}
