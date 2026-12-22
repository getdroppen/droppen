use std::time::{Duration, SystemTime};

use super::*;
use crate::schedule::testing::{self, paths, schedule, task};
use droppen_base::time::iso8601;
use droppen_instance::db::{ScheduleRow, SCHEMA};

/// Put raw task payloads in the table, as a build that wrote them did.
fn seed(db: &Db, rows: &[(&str, &str)]) {
    db.schedules(|s| {
        for (id, payload) in rows {
            s.put_legacy(&LegacyRow {
                id: (*id).into(),
                payload: (*payload).into(),
            })?;
        }
        Ok(())
    })
    .expect("seed the task table");
}

/// What the binary before this one makes of its table: its own reader, over
/// every row.
fn older_binary_reads(db: &Db) -> Vec<ScheduledTask> {
    db.schedules_read(|s| read_rows(s))
        .expect("read")
        .into_iter()
        .filter_map(|(_, task)| task)
        .collect()
}

fn legacy_ids(db: &Db) -> Vec<String> {
    db.schedules_read(|s| s.legacy_rows())
        .expect("read")
        .into_iter()
        .map(|row| row.id)
        .collect()
}

/// A task row as the binary before this one writes it.
fn old_row(id: &str, enabled: bool, updated_at: &str) -> String {
    serde_json::json!({
        "id": id, "name": format!("task {id}"), "enabled": enabled, "source": "codex", "expr": "*/30 * * * *",
        "cwd": "/w", "prompt": "check", "model": null, "effort": null, "permission": "read-only", "skipIfBusy": false,
        "createdAt": "2026-12-01T00:00:00.000Z", "updatedAt": updated_at,
        "nextRunAt": null, "lastRunAt": null, "lastStatus": null, "lastError": null, "lastSessionId": null,
    })
    .to_string()
}

#[test]
fn a_hand_edited_entry_costs_only_the_field_it_broke() {
    let task = task_at(
        &serde_json::from_str(r#"{"id":"a","expr":"0 9 * * *","cwd":7,"enabled":"yes","lastStatus":"nonsense"}"#).expect("json"),
        0,
    );
    assert_eq!(task.expr, "0 9 * * *");
    assert_eq!(task.cwd, "", "a number where a path belongs is no path");
    assert!(!task.enabled, "an unreadable `enabled` never starts a CLI");
    assert_eq!(task.last_status, Nullable(None));
    assert_eq!(task.name, "task 1", "a missing name is numbered by position");
    assert!(task.skip_if_busy, "the safe default survives a missing field");
}

#[test]
fn a_payload_written_before_sources_existed_reads_as_claude() {
    let read = |payload: &str| task_at(&serde_json::from_str(payload).expect("json"), 0).source;
    assert_eq!(read(r#"{"id":"a","expr":"0 9 * * *"}"#), Source::Claude);
    assert_eq!(read(r#"{"id":"b","expr":"0 9 * * *","source":"codex"}"#), Source::Codex);
    assert_eq!(
        read(r#"{"id":"c","expr":"0 9 * * *","source":"gopher"}"#),
        Source::Claude,
        "an unknown CLI is not a third one"
    );
}

/// The first start of this binary: every task comes over with its id, as a
/// schedule that starts exactly as the task did, and its last run with it so
/// that "skip if busy" still knows the session it started.
#[test]
fn the_task_rows_come_over_once_with_their_ids_and_their_last_run() {
    let (_dir, paths) = paths();
    let db = store::db(&paths);
    let mut busy = serde_json::from_str::<Value>(&old_row("t1", true, "2026-12-01T00:00:00.000Z")).expect("json");
    busy["lastRunAt"] = "2026-12-20T09:00:00.000Z".into();
    busy["lastStatus"] = "ok".into();
    busy["lastSessionId"] = "abc".into();
    busy["nextRunAt"] = "2026-12-20T09:30:00.000Z".into();
    seed(
        &db,
        &[
            ("t1", &busy.to_string()),
            ("t2", &old_row("t2", false, "2026-12-01T00:00:00.000Z")),
            ("broken", "{not json"),
        ],
    );

    let done = reconcile(&db).expect("reconcile");
    assert_eq!(
        done,
        Reconciled {
            imported: 2,
            updated: 0,
            deleted: 0,
            runs: 1
        }
    );

    let t1 = testing::get(&db, "t1");
    assert_eq!(t1.status(), Some(ScheduleStatus::Active));
    assert_eq!(t1.trigger(), Some(ScheduleTrigger::Cron("*/30 * * * *".into())));
    let Some(ScheduleAction::StartSession(action)) = t1.action() else {
        panic!("a start")
    };
    assert_eq!(
        (action.source, action.permission.0.as_deref(), action.model.0.as_deref()),
        (Source::Codex, Some("read-only"), None)
    );
    let body = t1.body.as_ref().expect("body");
    assert!(body.legacy_start, "it starts the way the task did");
    assert!(body.mirrored);
    assert_eq!(body.overlap(), ScheduleOverlap::Allow, "skipIfBusy false");
    assert_eq!(body.missed(), ScheduleMissed::Skip);
    assert_eq!(t1.row.next_run_ms, ms_of("2026-12-20T09:30:00.000Z"), "its next time as the task had it");
    let last = db
        .schedules_read(|s| store::newest_started(s, "t1"))
        .expect("read")
        .expect("its last run");
    assert_eq!(last.row.session_ref.as_deref(), Some("codex/abc"));
    assert_eq!(testing::get(&db, "t2").status(), Some(ScheduleStatus::Paused));

    assert_eq!(
        legacy_ids(&db),
        ["t1", "t2", "broken"],
        "the task rows are all still there, the unreadable one too"
    );
    assert_eq!(
        reconcile(&db).expect("again"),
        Reconciled::default(),
        "and a second start brings nothing over twice"
    );
}

/// The binary before this one, reading the mirror, sees the task as this
/// one runs it — and the run this one made.
#[test]
fn an_older_binary_reads_the_task_as_this_one_runs_it() {
    let (_dir, paths) = paths();
    let db = store::db(&paths);
    let mut stored = task("t", "0 9 * * *", "/w");
    stored.row.next_run_ms = Some(ms(SystemTime::now() + Duration::from_secs(60)));
    testing::put(&db, stored);
    let now = ms(SystemTime::now());
    db.schedules(|s| {
        store::put_run(
            s,
            &Run::new(NewRun {
                id: "r".into(),
                schedule_id: "t",
                scheduled_ms: now,
                fired_ms: now,
                trigger: ScheduleRunTrigger::Timer,
                status: ScheduleRunStatus::Started,
                session_ref: Some("claude/sess".into()),
                error: None,
            }),
        )?;
        let mut stored = Stored::from_row(s.get("t")?.expect("there"));
        store::put(s, &mut stored)
    })
    .expect("a run");

    let seen = older_binary_reads(&db);
    assert_eq!(seen.len(), 1);
    let task = &seen[0];
    assert_eq!((task.id.as_str(), task.expr.as_str(), task.enabled), ("t", "0 9 * * *", true));
    assert_eq!(task.last_status.0, Some(TaskStatus::Ok));
    assert_eq!(
        task.last_session_id.0.as_deref(),
        Some("sess"),
        "its busy check asks about the session this one started"
    );
    assert!(task.next_run_at.0.is_some());
}

/// Only a schedule an older binary would run exactly as this one does has a
/// row there; changing one so it no longer would takes its row away.
#[test]
fn only_what_an_older_binary_would_run_the_same_is_mirrored() {
    let (_dir, paths) = paths();
    let db = store::db(&paths);
    testing::put(&db, task("legacy", "0 9 * * *", "/w"));
    let at = ScheduleTrigger::At(iso8601(SystemTime::now() + Duration::from_secs(3600)));
    testing::put(&db, schedule("one-shot", at, testing::start("/w", "x"), ScheduleStatus::Active));
    testing::put(
        &db,
        schedule(
            "new",
            ScheduleTrigger::Cron("0 9 * * *".into()),
            testing::start("/w", "x"),
            ScheduleStatus::Active,
        ),
    );
    assert_eq!(legacy_ids(&db), ["legacy"]);

    store::update(&db, "legacy", |stored| {
        stored.body_mut().jitter_seconds = 60;
        Ok::<_, store::Refused>(Some(()))
    })
    .expect("jitter it")
    .expect("not refused");
    assert!(
        legacy_ids(&db).is_empty(),
        "an older binary would run it on the minute, so it is not given it"
    );
    assert!(!testing::get(&db, "legacy").body.expect("body").mirrored);

    store::update(&db, "legacy", |stored| {
        stored.body_mut().jitter_seconds = 0;
        Ok::<_, store::Refused>(Some(()))
    })
    .expect("put it back")
    .expect("not refused");
    assert_eq!(legacy_ids(&db), ["legacy"]);
    assert!(store::delete(&db, "legacy").expect("delete"));
    assert!(legacy_ids(&db).is_empty(), "a deleted schedule is gone for an older binary too");
}

/// A task carrying a start option an older binary has no field for would
/// run there without it, so it is not given a row there.
#[test]
fn a_task_with_a_start_option_is_not_mirrored() {
    let (_dir, paths) = paths();
    let db = store::db(&paths);
    let mut stored = task("titled", "0 9 * * *", "/w");
    let Some(ScheduleAction::StartSession(mut action)) = stored.action() else {
        panic!("a start")
    };
    action.title = droppen_http::openapi_ext::Optional(Some("nightly".into()));
    stored.body_mut().set_action(&ScheduleAction::StartSession(action));
    testing::put(&db, stored);
    assert!(legacy_ids(&db).is_empty());
    assert!(!exact(&testing::get(&db, "titled")));
}

/// An older binary reads a CLI it does not know as Claude, so a schedule on
/// any other CLI is never given a row there, nor shown by the task routes.
#[test]
fn a_schedule_on_a_cli_an_older_binary_cannot_name_is_not_mirrored() {
    let (_dir, paths) = paths();
    let db = store::db(&paths);
    let mut stored = task("acp", "0 9 * * *", "/w");
    let Some(ScheduleAction::StartSession(mut action)) = stored.action() else {
        panic!("a start")
    };
    action.source = Source::Acp;
    stored.body_mut().set_action(&ScheduleAction::StartSession(action));
    testing::put(&db, stored);

    assert!(legacy_ids(&db).is_empty(), "it would run there as Claude");
    assert!(!drawable(&testing::get(&db, "acp")));
    assert!(tasks(&db).expect("tasks").is_empty());
}

/// A mirrored schedule this binary does not know all of stays, byte for byte,
/// where the row an older binary has for it is gone or was edited: a binary
/// that knows it, or a person, decides about it.
#[test]
fn a_mirrored_schedule_this_binary_does_not_know_is_not_taken_back() {
    let with = |state: &str, extra: &str| ScheduleRow {
        id: "newer".into(),
        state: state.into(),
        next_run_ms: Some(1),
        action_kind: "start_session".into(),
        target_ref: None,
        created_ms: 0,
        updated_ms: 0,
        finished_ms: None,
        payload: format!(
            r#"{{ "mirrored":true, "updatedAt":"2027-01-01T00:00:00.000Z", {extra} "name":"later", "trigger":{{"cron":"0 9 * * *"}}, "action":{{"kind":"start_session","source":"claude","cwd":"/w","prompt":"go"}} }}"#
        ),
    };
    let edited = LegacyRow {
        id: "newer".into(),
        payload: old_row("newer", false, "2027-02-01T00:00:00.000Z"),
    };
    for (row, known) in [
        (with("active", r#""onlyOnPower":true,"#), false),
        (with("suspended", ""), false),
        (with("active", ""), true),
    ] {
        for left in [None, Some(&edited)] {
            let (_dir, paths) = paths();
            let db = store::db(&paths);
            db.schedules(|s| {
                s.put(&row)?;
                left.map_or(Ok(()), |left| s.put_legacy(left))
            })
            .expect("seed");
            for _ in 0..2 {
                reconcile(&db).expect("a start");
            }
            let after = db.schedules_read(|s| s.get("newer")).expect("read");
            let gone = known && left.is_none();
            assert_eq!(after.is_none(), gone, "{}: only one this binary knows is taken back", row.state);
            assert_eq!(after.as_ref() == Some(&row), !known, "{}", row.state);
        }
    }
}

/// While an older binary ran, it created a task, edited one, deleted one and
/// ran one; when this binary comes back, all four are taken in — and a
/// schedule deleted here before the demotion stays deleted.
#[test]
fn what_an_older_binary_did_is_taken_back() {
    let (_dir, paths) = paths();
    let db = store::db(&paths);
    for id in ["edited", "deleted", "ran", "deleted-here"] {
        testing::put(&db, task(id, "0 9 * * *", "/w"));
    }
    let at = ScheduleTrigger::At(iso8601(SystemTime::now() + Duration::from_secs(3600)));
    testing::put(&db, schedule("one-shot", at, testing::start("/w", "x"), ScheduleStatus::Active));
    assert!(store::delete(&db, "deleted-here").expect("delete"));
    // A run made here first: the older binary's is newer, and still comes over.
    let earlier = ms(SystemTime::now() - Duration::from_secs(3600));
    db.schedules(|s| {
        let run = Run::new(NewRun {
            id: "earlier".into(),
            schedule_id: "ran",
            scheduled_ms: earlier,
            fired_ms: earlier,
            trigger: ScheduleRunTrigger::Timer,
            status: ScheduleRunStatus::Started,
            session_ref: None,
            error: None,
        });
        store::put_run(s, &run)
    })
    .expect("a run made here");
    let before = legacy_ids(&db);
    assert_eq!(before, ["edited", "deleted", "ran"]);

    // The older binary's turn: it rewrites its whole table, as it does.
    let rows = db.schedules_read(|s| s.legacy_rows()).expect("read");
    let mut edited: Value = serde_json::from_str(&rows[0].payload).expect("json");
    edited["enabled"] = false.into();
    edited["prompt"] = "a new prompt".into();
    edited["updatedAt"] = iso8601(SystemTime::now() + Duration::from_secs(5)).into();
    let mut ran: Value = serde_json::from_str(&rows[2].payload).expect("json");
    let ran_at = iso8601(SystemTime::now() + Duration::from_secs(5));
    ran["lastRunAt"] = ran_at.clone().into();
    ran["lastStatus"] = "failed".into();
    ran["lastError"] = "the working directory is gone".into();
    db.schedules(|s| {
        for row in s.legacy_rows()? {
            s.delete_legacy(&row.id)?;
        }
        s.put_legacy(&LegacyRow {
            id: "edited".into(),
            payload: edited.to_string(),
        })?;
        s.put_legacy(&LegacyRow {
            id: "ran".into(),
            payload: ran.to_string(),
        })?;
        s.put_legacy(&LegacyRow {
            id: "created".into(),
            payload: old_row("created", true, "2026-12-22T00:00:00.000Z"),
        })
    })
    .expect("the older binary's writes");

    let done = reconcile(&db).expect("reconcile");
    assert_eq!(
        done,
        Reconciled {
            imported: 1,
            updated: 1,
            deleted: 1,
            runs: 1
        }
    );

    let edited = testing::get(&db, "edited");
    assert_eq!(edited.status(), Some(ScheduleStatus::Paused));
    let Some(ScheduleAction::StartSession(action)) = edited.action() else {
        panic!("a start")
    };
    assert_eq!(action.prompt, "a new prompt");
    assert!(store::get(&db, "deleted").expect("read").is_none(), "deleted there, deleted here");
    assert!(
        store::get(&db, "deleted-here").expect("read").is_none(),
        "and one deleted here does not come back"
    );
    let failed = db
        .schedules_read(|s| store::newest_run(s, "ran"))
        .expect("read")
        .expect("the run it made");
    assert_eq!(failed.status(), Some(ScheduleRunStatus::Failed));
    assert_eq!(failed.body().error.as_deref(), Some("the working directory is gone"));
    assert_eq!(failed.row.fired_ms, ms_of(&ran_at).expect("a stamp"));
    assert!(testing::get(&db, "created").body.expect("body").legacy_start);
    assert!(
        store::get(&db, "one-shot").expect("read").is_some(),
        "a schedule the older binary never had a row for is not taken as deleted there"
    );

    assert_eq!(reconcile(&db).expect("again"), Reconciled::default(), "settled");
}

/// An import that cannot run — the schedule tables are not there — changes
/// nothing, and the next try, once they are, brings every task over.
#[test]
fn a_failed_import_changes_nothing_and_the_next_one_succeeds() {
    let (_dir, paths) = paths();
    let path = paths.instance_db();
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("dir");
    let previous = Db::open_with(&path, &SCHEMA[..16], droppen_instance::db::Durability::Committed);
    previous
        .write(|tx| {
            tx.execute(
                "INSERT INTO scheduled_tasks (id, payload) VALUES ('t1', ?1)",
                [old_row("t1", true, "2026-12-01T00:00:00.000Z")],
            )
        })
        .expect("seed");
    assert!(reconcile(&previous).is_err(), "no schedule tables, no import");
    let untouched: i64 = previous
        .read(|conn| conn.query_row("SELECT count(*) FROM scheduled_tasks", [], |row| row.get(0)))
        .expect("count");
    assert_eq!(untouched, 1);
    drop(previous);

    let current = Db::open(&path);
    assert_eq!(reconcile(&current).expect("reconcile").imported, 1);
}

#[test]
fn an_expression_an_older_binary_could_not_parse_is_kept_as_the_problem() {
    let (_dir, paths) = paths();
    let db = store::db(&paths);
    let mut row: Value = serde_json::from_str(&old_row("t", true, "2026-12-01T00:00:00.000Z")).expect("json");
    row["expr"] = "nonsense".into();
    row["lastRunAt"] = "2026-12-20T00:00:00.000Z".into();
    row["lastStatus"] = "invalidExpression".into();
    row["lastError"] = "bad field".into();
    seed(&db, &[("t", &row.to_string())]);
    assert_eq!(reconcile(&db).expect("reconcile").runs, 0, "a problem is not a run");
    let task = tasks(&db).expect("tasks").remove(0);
    assert_eq!(task.last_status.0, Some(TaskStatus::InvalidExpression));
    assert_eq!(task.last_error.0.as_deref(), Some("bad field"));
}

/// An older binary that ran a mirrored task moved its next time on without
/// marking the task edited. Back here, that time is taken: the one the older
/// binary already dealt with is neither run again, if it is still within the
/// grace, nor recorded as missed, if it is past it.
#[test]
fn a_time_an_older_binary_already_ran_is_not_run_again() {
    let (_dir, paths) = paths();
    let db = store::db(&paths);
    let now = SystemTime::now();
    let theirs_next = now + Duration::from_secs(20 * 60);
    for (id, due) in [("soon", now - Duration::from_secs(2 * 60)), ("later", now - Duration::from_secs(10 * 60))] {
        let mut stored = task(id, "*/30 * * * *", "/w");
        stored.row.next_run_ms = Some(ms(due));
        testing::put(&db, stored);
        // The older binary's run of it, a second after its time.
        let row = db
            .schedules_read(|s| s.legacy_rows())
            .expect("read")
            .into_iter()
            .find(|row| row.id == id)
            .expect("mirrored");
        let mut ran: Value = serde_json::from_str(&row.payload).expect("json");
        ran["lastRunAt"] = iso8601(due + Duration::from_secs(1)).into();
        ran["lastStatus"] = "ok".into();
        ran["lastSessionId"] = format!("older-{id}").into();
        ran["nextRunAt"] = iso8601(theirs_next).into();
        db.schedules(|s| {
            s.put_legacy(&LegacyRow {
                id: id.into(),
                payload: ran.to_string(),
            })
        })
        .expect("the older binary's write");
    }

    assert_eq!(reconcile(&db).expect("reconcile").runs, 2);
    for id in ["soon", "later"] {
        assert_eq!(testing::get(&db, id).row.next_run_ms, Some(ms(theirs_next)), "{id}");
    }
    assert!(
        crate::schedule::runner::claim_due(&db, now).expect("claim").is_empty(),
        "nothing it ran is run again"
    );
    for id in ["soon", "later"] {
        let runs = store::runs(&db, id, None, 10).expect("runs");
        assert_eq!(runs.len(), 1, "{id}: only the older binary's run, no missed one");
        assert_eq!(runs[0].status, ScheduleRunStatus::Started, "{id}");
    }
}

/// An older binary leaves its "does not parse" status in place when the
/// expression is fixed; the fix it made is taken, and the problem with it.
#[test]
fn an_expression_an_older_binary_fixed_drops_its_problem() {
    let (_dir, paths) = paths();
    let db = store::db(&paths);
    let mut row: Value = serde_json::from_str(&old_row("t", true, "2026-12-01T00:00:00.000Z")).expect("json");
    row["expr"] = "nonsense".into();
    row["lastRunAt"] = "2026-12-20T00:00:00.000Z".into();
    row["lastStatus"] = "invalidExpression".into();
    row["lastError"] = "bad field".into();
    seed(&db, &[("t", &row.to_string())]);
    reconcile(&db).expect("reconcile");
    assert!(testing::get(&db, "t").body.expect("body").problem.is_some());

    row["expr"] = "0 9 * * *".into();
    row["updatedAt"] = "2026-12-21T00:00:00.000Z".into();
    row["nextRunAt"] = iso8601(SystemTime::now() + Duration::from_secs(3600)).into();
    seed(&db, &[("t", &row.to_string())]);
    assert_eq!(reconcile(&db).expect("reconcile").updated, 1);
    let body = testing::get(&db, "t").body.expect("body");
    assert_eq!((body.problem, body.problem_at), (None, None));
    let task = tasks(&db).expect("tasks").remove(0);
    assert_ne!(task.last_status.0, Some(TaskStatus::InvalidExpression), "{task:?}");
}

/// An expression the older binary says does not parse is not run here on a
/// time kept from before: the schedule has no next time until it is fixed.
#[test]
fn a_task_an_older_binary_could_not_parse_keeps_no_next_time() {
    let (_dir, paths) = paths();
    let db = store::db(&paths);
    let now = SystemTime::now();
    let mut stored = task("t", "*/30 * * * *", "/w");
    stored.row.next_run_ms = Some(ms(now - Duration::from_secs(60)));
    testing::put(&db, stored);
    let row = db.schedules_read(|s| s.legacy_rows()).expect("read").remove(0);
    let mut said: Value = serde_json::from_str(&row.payload).expect("json");
    // Said after the task was last edited, as a run of it is.
    said["lastRunAt"] = iso8601(now + Duration::from_secs(5)).into();
    said["lastStatus"] = "invalidExpression".into();
    said["lastError"] = "bad field".into();
    said["nextRunAt"] = Value::Null;
    seed(&db, &[("t", &said.to_string())]);

    reconcile(&db).expect("reconcile");
    let after = testing::get(&db, "t");
    assert_eq!(after.row.next_run_ms, None);
    assert_eq!(after.body.and_then(|body| body.problem).as_deref(), Some("bad field"));
    assert!(crate::schedule::runner::claim_due(&db, now).expect("claim").is_empty());
}
