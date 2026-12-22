use std::time::{Duration, SystemTime};

use super::*;
use crate::schedule::testing::{self, paths, schedule, task};

fn at(offset: Duration) -> ScheduleTrigger {
    ScheduleTrigger::At(iso8601(SystemTime::now() + offset))
}

/// A due schedule's row as a newer binary would have written it, with
/// `state` and `payload`.
fn newer_row(state: &str, payload: &str) -> ScheduleRow {
    ScheduleRow {
        id: "newer".into(),
        state: state.into(),
        next_run_ms: Some(1),
        action_kind: "start_session".into(),
        target_ref: None,
        created_ms: 0,
        updated_ms: 0,
        finished_ms: None,
        payload: payload.into(),
    }
}

/// A newer binary's schedule that uses something this one does not know is
/// left exactly as it is by everything that reads or writes schedules: never
/// due, never given a time, never changed or pruned. It is listed apart, with
/// what is not known, and can be deleted.
#[test]
fn a_schedule_this_binary_does_not_know_all_of_is_left_alone() {
    use crate::schedule::{legacy, runner};
    // Spaces and order that this binary would not write, so that a rewrite
    // shows whatever it changes.
    let whole = r#"{ "updatedAt":"2027-01-01T00:00:00.000Z", "name":"later", "trigger":{"cron":"* * * * *"}, "action":{"prompt":"go","kind":"start_session","source":"claude","cwd":"/w"}, "missed":"run_once" }"#;
    let with = |from: &str, to: &str| {
        assert!(whole.contains(from), "{from}");
        whole.replace(from, to)
    };
    let cases = [
        ("suspended", whole.to_string(), "state \"suspended\""),
        ("active", with(r#""missed""#, r#""onlyOnPower":true, "missed""#), "onlyOnPower"),
        ("active", with(r#""run_once""#, r#""run_all""#), "missed \"run_all\""),
        ("active", with(r#"{"cron""#, r#"{"timezone":"UTC","cron""#), "trigger.timezone"),
        ("active", with(r#"{"cron":"* * * * *"}"#, r#"{"event":"push"}"#), "trigger.event"),
        (
            "active",
            with(r#""prompt":"go""#, r#""prompt":"go","sandbox":"strict""#),
            "action.sandbox",
        ),
        ("active", with(r#""start_session""#, r#""send_message""#), "action.kind \"send_message\""),
        (
            "active",
            with(r#""cwd":"/w""#, r#""cwd":"/w","afterRun":"delete""#),
            "action.afterRun \"delete\"",
        ),
    ];
    for (state, payload, unknown) in cases {
        let (_dir, paths) = paths();
        let db = db(&paths);
        let row = newer_row(state, &payload);
        db.schedules(|s| s.put(&row)).expect("seed");
        let read = || db.schedules_read(|s| s.get("newer")).expect("read");

        let now = SystemTime::now();
        assert!(runner::claim_due(&db, now).expect("a tick").is_empty(), "{unknown}: it does not run");
        legacy::reconcile(&db).expect("reconcile");
        runner::boot(&db, now);
        assert_eq!(
            update(&db, "newer", |_| Ok::<_, Refused>(Some(()))).expect("update"),
            Ok(None),
            "{unknown}"
        );
        assert_eq!(read(), Some(row.clone()), "{unknown}: byte for byte");
        assert!(runs(&db, "newer", None, 10).expect("runs").is_empty(), "{unknown}");

        let listed = list(&db).expect("list");
        assert_eq!((listed.total, listed.schedules.len()), (0, 0), "{unknown}");
        let [apart] = listed.unsupported.as_slice() else {
            panic!("{unknown}: listed apart: {:?}", listed.unsupported)
        };
        assert_eq!((apart.id.as_str(), apart.name.as_str()), ("newer", "later"), "{unknown}");
        assert_eq!(apart.unknown, [unknown]);
        assert!(apart.reason.contains(unknown), "{}", apart.reason);

        // Waiting for its next time, or finished longer ago than any is kept.
        for (state, next, finished) in [("active", None, None), ("completed", None, Some(1))] {
            let row = ScheduleRow {
                state: if unknown.starts_with("state") { "suspended" } else { state }.into(),
                next_run_ms: next,
                finished_ms: finished,
                ..row.clone()
            };
            db.schedules(|s| s.put(&row)).expect("seed");
            runner::boot(&db, now);
            assert_eq!(prune(&db, now).expect("prune"), (0, 0), "{unknown}: {state}");
            assert_eq!(read(), Some(row), "{unknown}: {state}, byte for byte");
        }
        assert!(delete(&db, "newer").expect("delete"), "{unknown}: but it can be removed");
        assert_eq!(read(), None);
    }
}

/// A schedule a newer binary wrote without using anything new, or only keys
/// it says may be ignored, runs here, and keeps those keys through the writes
/// of a run.
#[test]
fn a_newer_schedule_that_uses_nothing_unknown_runs_and_keeps_its_keys() {
    let (_dir, paths) = paths();
    let db = db(&paths);
    let payload = serde_json::json!({
        "name": "later",
        "trigger": {"cron": "* * * * *", "timezone": null, "note": "mornings"},
        "action": {"kind": "start_session", "source": "claude", "cwd": "/w", "prompt": "go", "sandbox": null, "note": "ask first"},
        "onlyOnPower": null,
        "jitterSeconds": null,
        "legacyStart": null,
        "mirrored": null,
        "color": "red",
        "ignorable": ["trigger.note", "action.note", "color"],
    });
    let now = SystemTime::now();
    let row = ScheduleRow {
        next_run_ms: Some(ms(now)),
        ..newer_row("active", &payload.to_string())
    };
    db.schedules(|s| s.put(&row)).expect("seed");

    let claims = crate::schedule::runner::claim_due(&db, now).expect("a tick");
    assert_eq!(claims.len(), 1, "it runs");
    let listed = list(&db).expect("list");
    assert_eq!((listed.total, listed.unsupported.len()), (1, 0));
    let after = db.schedules_read(|s| s.get("newer")).expect("read").expect("there");
    assert!(after.next_run_ms > row.next_run_ms, "written back, with its next time");
    let after: Value = serde_json::from_str(&after.payload).expect("json");
    for key in ["trigger", "action", "onlyOnPower", "color", "ignorable"] {
        assert_eq!(after[key], payload[key], "{key}");
    }
}

/// Deleting a schedule takes the older binary's row for it even where this
/// one cannot read that there is one: left there, the next start would take
/// it in again as a new schedule.
#[test]
fn deleting_a_schedule_this_binary_cannot_read_leaves_nothing_to_bring_it_back() {
    let (_dir, paths) = paths();
    let db = db(&paths);
    db.schedules(|s| {
        s.put(&newer_row("active", r#"{"name":"later","mirrored":true,"overlap":"queue"}"#))?;
        s.put_legacy(&droppen_instance::db::LegacyRow {
            id: "newer".into(),
            payload: r#"{"id":"newer","enabled":true,"expr":"0 9 * * *","cwd":"/w","prompt":"go"}"#.into(),
        })
    })
    .expect("seed");
    assert!(delete(&db, "newer").expect("delete"));
    crate::schedule::legacy::reconcile(&db).expect("the next start");
    let listed = list(&db).expect("list");
    assert_eq!((listed.schedules.len(), listed.unsupported.len()), (0, 0), "it stays deleted");
}

/// A run a newer binary recorded keeps what this one cannot read of it when
/// the end of its first turn is noted.
#[test]
fn a_run_keeps_what_this_binary_cannot_read_of_it() {
    let (_dir, paths) = paths();
    let db = db(&paths);
    let payload = serde_json::json!({
        "trigger": "webhook",
        "lateByMs": 7,
        "error": null,
        "warning": "careful",
        "archive": "deferred",
        "attempt": 2,
    });
    db.schedules(|s| {
        s.put(&newer_row("active", "{}"))?;
        s.put_run(&RunRow {
            id: "r".into(),
            schedule_id: "newer".into(),
            scheduled_ms: 1_000,
            fired_ms: 1_000,
            status: "started".into(),
            session_ref: Some("claude/s".into()),
            finished_ms: None,
            outcome: None,
            payload: payload.to_string(),
        })
    })
    .expect("seed");
    assert!(finish_first_turn(&db, "claude/s", ScheduleRunOutcome::Error, Some("it broke".into()), 3_000).expect("finish"));

    let row = db.schedules_read(|s| s.newest_run("newer", None)).expect("read").expect("there");
    let after: Value = serde_json::from_str(&row.payload).expect("json");
    for key in ["trigger", "lateByMs", "warning", "archive", "attempt"] {
        assert_eq!(after[key], payload[key], "{key}");
    }
    assert_eq!(after["error"], "it broke");
    let read = runs(&db, "newer", None, 10).expect("runs");
    assert_eq!(
        (read[0].late_by_ms, read[0].warning.0.as_deref()),
        (7, Some("careful")),
        "and the rest of it reads"
    );
}

/// A key this binary sets or clears on a run is as it left it, whatever it
/// held before; one it does not touch keeps a value this binary cannot read.
#[test]
fn what_this_binary_sets_on_a_run_is_not_undone_by_what_it_could_not_read() {
    let unread = serde_json::json!({
        "lateByMs": "10s",
        "error": {"code": 1},
        "warning": ["careful"],
        "archive": "deferred",
        "archiveDueMs": "soon",
        "archiveError": {"code": "busy"},
    });
    let read = || {
        Run::from_row(RunRow {
            id: "r".into(),
            schedule_id: "t".into(),
            scheduled_ms: 0,
            fired_ms: 0,
            status: "started".into(),
            session_ref: None,
            finished_ms: None,
            outcome: None,
            payload: unread.to_string(),
        })
    };
    let written = |run: &Run| serde_json::from_str::<Value>(&run.to_row().payload).expect("json");
    let mut untouched = written(&read());
    assert_eq!(untouched["trigger"], Value::Null, "a key it did not have");
    untouched.as_object_mut().expect("an object").remove("trigger");
    assert_eq!(untouched, unread);

    type Set = fn(&mut Run);
    let sets: [(&str, Set, Set, Value); 5] = [
        ("error", |run| run.set_error(Some("no".into())), |run| run.set_error(None), "no".into()),
        (
            "warning",
            |run| run.set_warning(Some("no".into())),
            |run| run.set_warning(None),
            "no".into(),
        ),
        (
            "archive",
            |run| run.set_archive(Some(ScheduleRunArchive::GaveUp)),
            |run| run.set_archive(None),
            "gave_up".into(),
        ),
        (
            "archiveDueMs",
            |run| run.set_archive_due(Some(5)),
            |run| run.set_archive_due(None),
            5.into(),
        ),
        (
            "archiveError",
            |run| run.set_archive_error(Some("no".into())),
            |run| run.set_archive_error(None),
            "no".into(),
        ),
    ];
    for (key, set, clear, value) in sets {
        for (change, expected) in [(set, value), (clear, Value::Null)] {
            let mut run = read();
            change(&mut run);
            let mut after = unread.clone();
            after[key] = expected;
            after["trigger"] = Value::Null;
            assert_eq!(written(&run), after, "{key}");
        }
    }
}

#[test]
fn a_known_schedule_reads_back_on_the_wire() {
    let (_dir, paths) = paths();
    let db = db(&paths);
    let mut stored = schedule("a", at(Duration::from_secs(3600)), testing::start("/w", "remind"), ScheduleStatus::Active);
    stored.row.next_run_ms = Some(1_000);
    testing::put(&db, stored);
    let listed = list(&db).expect("list");
    assert_eq!((listed.total, listed.schedules.len(), listed.unsupported.len()), (1, 1, 0));
    let schedule = &listed.schedules[0];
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

/// Two requests under one key at the same moment make one schedule: the second
/// write finds the first. Another session's key, or another key, is another.
#[test]
fn a_key_makes_one_schedule() {
    let (_dir, paths) = paths();
    let db = db(&paths);
    let make = |id: &str, who: &str, key: &str| {
        let mut stored = task(id, "0 9 * * *", "/w");
        stored.body_mut().set_created_by(who, Some(key));
        let made = insert(&db, stored, |_| id.into()).expect("write").expect("stored");
        made.id().to_string()
    };
    assert_eq!(make("a", "claude/x", "k"), "a");
    assert_eq!(make("b", "claude/x", "k"), "a");
    assert_eq!(make("c", "claude/y", "k"), "c");
    assert_eq!(make("d", "claude/x", "l"), "d");
    assert_eq!(list(&db).expect("list").total, 3);
    assert!(delete(&db, "a").expect("delete"));
    assert_eq!(make("e", "claude/x", "k"), "e", "one that is gone does not come back");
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
