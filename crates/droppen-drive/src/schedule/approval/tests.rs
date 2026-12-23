use std::sync::{Arc, LazyLock};
use std::time::Duration;

use super::*;
use crate::schedule::store::{self, Refused};
use crate::schedule::testing::{self, schedule, task};
use droppen_base::time::iso8601;
use droppen_http::openapi_ext::{Nullable, Optional};
use droppen_instance::db::Db;
use droppen_sessions::Source;

const DAILY: &str = "0 9 * * *";

fn agent() -> Writer {
    Writer::Agent("claude/boss".into())
}

fn person() -> Writer {
    Writer::Person("user:ada".into())
}

/// The providers of the fake drive: Claude's, which knows `plan`,
/// `acceptEdits` and `bypassPermissions`, and none for the other CLIs.
static PROVIDERS: LazyLock<Arc<ProviderRegistry>> = LazyLock::new(|| {
    let dir = tempfile::tempdir().expect("tempdir");
    testing::state(dir.path()).drive.providers.clone()
});

/// A write by `writer` at `now`.
fn by(writer: &Writer, now: SystemTime) -> Write<'_> {
    Write::new(writer, now, &PROVIDERS)
}

/// A start with `permission` and what `set` sets.
fn start(permission: Option<&str>, set: impl FnOnce(&mut StartSessionAction)) -> ScheduleAction {
    let mut start = StartSessionAction::new(Source::Claude, "/w".into(), "go".into());
    start.permission = Nullable(permission.map(str::to_string));
    set(&mut start);
    ScheduleAction::StartSession(start)
}

/// A dangerous daily schedule that nobody has to approve any more.
fn approved() -> Stored {
    schedule(
        "s",
        ScheduleTrigger::Cron(DAILY.into()),
        start(Some("bypassPermissions"), |_| {}),
        ScheduleStatus::Active,
    )
}

/// `stored` after `writer` did `edit` to it.
fn after(mut stored: Stored, writer: &Writer, edit: impl FnOnce(&mut Stored)) -> Stored {
    let done = by(writer, SystemTime::now()).change(&mut stored, false, |stored| {
        edit(stored);
        Ok(Some(()))
    });
    assert!(done.expect("not refused").is_some());
    stored
}

/// Change the start `stored` makes.
fn with_start(stored: &mut Stored, set: impl FnOnce(&mut StartSessionAction)) {
    let Some(ScheduleAction::StartSession(mut start)) = stored.action() else {
        panic!("a start")
    };
    set(&mut start);
    stored.body_mut().set_action(&ScheduleAction::StartSession(start));
}

fn waits_for(stored: &Stored) -> Vec<String> {
    stored.body.as_ref().and_then(|body| body.approval.clone()).expect("it waits").changed
}

fn seen(stored: &Stored) -> String {
    stored.body.as_ref().expect("a body").updated_at.clone()
}

/// Every CLI's modes without guard rails, from a session, wait; the same from
/// a person do not, and neither does a session's safe one.
#[test]
fn a_dangerous_schedule_a_session_makes_waits() {
    let made = |source: Source, permission: Option<&str>, writer: &Writer| {
        let action = start(permission, |start| start.source = source);
        let mut stored = schedule("s", ScheduleTrigger::Cron(DAILY.into()), action, ScheduleStatus::Active);
        stored.row.next_run_ms = Some(1);
        by(writer, SystemTime::now()).created(&mut stored);
        stored
    };
    for (source, permission) in [
        (Source::Claude, "bypassPermissions"),
        (Source::Claude, "BYPASSPERMISSIONS"),
        (Source::Codex, "full-access"),
        (Source::Codex, "danger-full-access"),
        (Source::Codex, "bypass-all"),
        (Source::Agy, "turbo"),
        (Source::Acp, "turbo"),
        (Source::Acp, "yolo"),
    ] {
        let waiting = made(source, Some(permission), &agent());
        assert_eq!(waiting.status(), Some(ScheduleStatus::NeedsApproval), "{source} {permission}");
        assert!(is_waiting(&waiting));
        assert_eq!(waiting.row.next_run_ms, None);
        let approval = waiting.body.expect("a body").approval.expect("what it waits for");
        assert_eq!(
            (approval.asked_by.as_str(), approval.changed.as_slice()),
            ("claude/boss", ["created".to_string()].as_slice())
        );
        assert_eq!(approval.then, ScheduleStatus::Active);
        assert!(
            !is_waiting(&made(source, Some(permission), &person())),
            "{source} {permission} from a person"
        );
    }
    for permission in [None, Some("plan"), Some("acceptEdits")] {
        assert!(!is_waiting(&made(Source::Claude, permission, &agent())), "{permission:?}");
    }
}

/// A mode is safe when its CLI is known to have it, spelled as it is there.
/// Any other word waits where a session has a hand in it: a CLI nothing here
/// knows the modes of has none that is safe.
#[test]
fn a_mode_nothing_knows_is_not_taken_to_be_safe() {
    let on = |source: Source, permission: Option<&str>| {
        let action = start(permission, |start| start.source = source);
        schedule("s", ScheduleTrigger::Cron(DAILY.into()), action, ScheduleStatus::Active)
    };
    for (source, permission) in [
        (Source::Claude, "unheard-of"),
        (Source::Claude, "Plan"),
        (Source::Claude, "PLAN"),
        (Source::Claude, "acceptedits"),
        (Source::Claude, " plan"),
        (Source::Claude, ""),
        (Source::Codex, "plan"),
        (Source::Agy, "plan"),
        (Source::Acp, "plan"),
        (Source::Acp, "code"),
    ] {
        let said = format!("{source} {permission:?}");
        let stored = || on(source, Some(permission));
        let mut made = stored();
        by(&agent(), SystemTime::now()).created(&mut made);
        assert!(is_waiting(&made), "{said} made by a session");
        let mut mine = stored();
        by(&person(), SystemTime::now()).created(&mut mine);
        assert!(!is_waiting(&mine), "{said} made by a person");

        let other = |s: &mut Stored| with_start(s, |start| start.prompt = "other".into());
        assert!(is_waiting(&after(stored(), &agent(), other)), "{said} changed by a session");
        assert!(!is_waiting(&after(stored(), &person(), other)), "{said} changed by a person");
        let moved = after(stored(), &agent(), |s| s.body_mut().jitter_seconds = 60);
        assert!(!is_waiting(&moved), "{said}: a change that is not about what it does");

        // To a mode that is known to be safe, or for an agent of its own, none.
        let safe = |s: &mut Stored| {
            with_start(s, |start| match source {
                Source::Acp => start.permission = Nullable(None),
                _ => (start.source, start.permission) = (Source::Claude, Nullable(Some("plan".into()))),
            });
        };
        for from in [stored(), made] {
            let changed = after(from, &agent(), safe);
            assert_eq!(changed.status(), Some(ScheduleStatus::Active), "{said} made safe by a session");
        }
    }
    let armed = after(on(Source::Claude, Some("plan")), &agent(), |s| {
        with_start(s, |start| start.permission = Nullable(Some("unheard-of".into())))
    });
    assert_eq!(waits_for(&armed), ["permission"]);
}

/// Who is told that a schedule waits is told why: a dangerous mode, one that
/// is not known, or none at all; and a session, what it can do about it.
#[test]
fn why_it_waits_is_said() {
    let dangerous = "it asks for a dangerous permission";
    let unknown = "a permission mode Droppen does not know";
    for (permission, why) in [
        (Some("bypassPermissions"), dangerous),
        (Some("YOLO"), dangerous),
        (Some("unheard-of"), unknown),
        (Some("Plan"), unknown),
        (None, "it names no permission mode"),
    ] {
        let action = start(permission, |_| {});
        let ScheduleAction::StartSession(start) = &action else {
            panic!("a start")
        };
        let told = notice(start, permission.is_none());
        assert!(told.contains(why), "{permission:?}: {told}");
        assert_eq!(told.contains("`permission` away (null)"), permission.is_some(), "{permission:?}: {told}");
        let stored = schedule("s", ScheduleTrigger::Cron(DAILY.into()), action, ScheduleStatus::NeedsApproval);
        let refused = refusal(&stored);
        assert_eq!(refused.status().as_u16(), 409);
        let words = refused.body()["error"].as_str().expect("words").to_string();
        assert!(words.contains("waiting for approval") && words.contains(why), "{words}");
        for said in [told, words] {
            assert!(!permission.is_some_and(|word| said.contains(word)), "it repeats the word: {said}");
        }
    }
}

/// What a session changes of an approved schedule and what it means, field by
/// field. The same from a person never makes it wait.
#[test]
fn what_an_approval_was_about_takes_another_one() {
    type Edit = fn(&mut Stored);
    let cases: Vec<(&str, Edit, bool)> = vec![
        ("prompt", |s| with_start(s, |start| start.prompt = "other".into()), true),
        ("cwd", |s| with_start(s, |start| start.cwd = "/other".into()), true),
        ("account", |s| with_start(s, |start| start.account = Optional(Some("other".into()))), true),
        (
            "permission",
            |s| with_start(s, |start| start.permission = Nullable(Some("yolo".into()))),
            true,
        ),
        ("source", |s| with_start(s, |start| start.source = Source::Codex), true),
        (
            "acpAgent",
            |s| with_start(s, |start| start.acp_agent = Optional(Some("other".into()))),
            true,
        ),
        ("name", |s| s.body_mut().name = "other".into(), true),
        ("expiresAt", |s| s.body_mut().expires_at = None, true),
        ("expiresAt", |s| s.body_mut().expires_at = Some("2099-01-02T00:00:00.000Z".into()), true),
        ("maxRuns", |s| s.body_mut().max_runs = None, true),
        ("maxRuns", |s| s.body_mut().max_runs = Some(6), true),
        (
            "an earlier end",
            |s| s.body_mut().expires_at = Some("2098-01-01T00:00:00.000Z".into()),
            false,
        ),
        ("fewer runs", |s| s.body_mut().max_runs = Some(4), false),
        (
            "another time",
            |s| s.body_mut().set_trigger(&ScheduleTrigger::Cron("30 8 * * *".into())),
            false,
        ),
        ("jitter", |s| s.body_mut().jitter_seconds = 60, false),
        ("model", |s| with_start(s, |start| start.model = Nullable(Some("opus".into()))), false),
        ("effort", |s| with_start(s, |start| start.effort = Nullable(Some("high".into()))), false),
        ("title", |s| with_start(s, |start| start.title = Optional(Some("t".into()))), false),
        (
            "reportTo",
            |s| with_start(s, |start| start.report_to = Optional(Some("claude/a".into()))),
            false,
        ),
        (
            "statusReceipts",
            |s| with_start(s, |start| start.status_receipts = Optional(Some(false))),
            false,
        ),
        ("switched off", |s| assert!(crate::schedule::switch(s, false, 1)), false),
    ];
    let bounded = || {
        let mut stored = approved();
        stored.body_mut().expires_at = Some("2099-01-01T00:00:00.000Z".into());
        stored.body_mut().max_runs = Some(5);
        stored
    };
    for (what, edit, waits) in cases {
        let changed = after(bounded(), &agent(), edit);
        assert_eq!(is_waiting(&changed), waits, "{what} by a session");
        if waits {
            assert_eq!(waits_for(&changed), [what], "{what}");
            assert_eq!(changed.row.next_run_ms, None, "{what}");
        }
        assert!(!is_waiting(&after(bounded(), &person(), edit)), "{what} by a person");
    }
    // A one-shot: another moment is the same thing once more, every day is not.
    let once = || {
        schedule(
            "s",
            ScheduleTrigger::At("2099-01-01T00:00:00.000Z".into()),
            start(Some("yolo"), |_| {}),
            ScheduleStatus::Active,
        )
    };
    let moved = after(once(), &agent(), |s| {
        s.body_mut().set_trigger(&ScheduleTrigger::At("2099-02-01T00:00:00.000Z".into()));
    });
    assert!(!is_waiting(&moved));
    let daily = after(once(), &agent(), |s| s.body_mut().set_trigger(&ScheduleTrigger::Cron(DAILY.into())));
    assert_eq!(waits_for(&daily), ["trigger"]);
    // A safe one may be changed at will, until it is no longer safe.
    let safe = schedule(
        "s",
        ScheduleTrigger::Cron(DAILY.into()),
        start(Some("plan"), |_| {}),
        ScheduleStatus::Active,
    );
    let changed = after(safe, &agent(), |s| with_start(s, |start| start.prompt = "other".into()));
    assert!(!is_waiting(&changed));
    let armed = after(changed, &agent(), |s| {
        with_start(s, |start| start.permission = Nullable(Some("yolo".into())))
    });
    assert_eq!(waits_for(&armed), ["permission"]);
}

/// One that is done was approved for no more than it did. A session that starts
/// it over, by whichever way there is, asks for more; a person may, and a safe
/// one may be started over by anybody.
#[test]
fn one_that_is_done_is_not_started_over_without_an_approval() {
    let now = SystemTime::now();
    let done = |permission: &str, trigger: ScheduleTrigger, status, runs| {
        let mut stored = schedule("s", trigger, start(Some(permission), |_| {}), ScheduleStatus::Active);
        stored.body_mut().run_count = runs;
        stored.set_status(status, ms(now));
        stored
    };
    let once = || ScheduleTrigger::At("2026-01-01T00:00:00.000Z".into());
    let daily = || ScheduleTrigger::Cron(DAILY.into());
    type Edit = fn(&mut Stored);
    let on: Edit = |s| assert!(crate::schedule::switch(s, true, 1));
    let cases: Vec<(&str, ScheduleTrigger, ScheduleStatus, u32, Edit, Vec<&str>)> = vec![
        (
            "a one-shot given another time",
            once(),
            ScheduleStatus::Completed,
            1,
            |s| {
                s.body_mut().set_trigger(&ScheduleTrigger::At("2099-01-01T00:00:00.000Z".into()));
                assert!(crate::schedule::switch(s, true, 1));
            },
            vec!["state", "runCount"],
        ),
        (
            "a one-shot switched on",
            once(),
            ScheduleStatus::Completed,
            1,
            on,
            vec!["state", "runCount"],
        ),
        ("one that missed its time", once(), ScheduleStatus::Completed, 0, on, vec!["state"]),
        ("maxRuns reached", daily(), ScheduleStatus::Completed, 3, on, vec!["state", "runCount"]),
        ("expired", daily(), ScheduleStatus::Expired, 2, on, vec!["state", "runCount"]),
        // Its end has gone by still, but it may run as often as at first.
        (
            "expired, its count alone",
            daily(),
            ScheduleStatus::Expired,
            2,
            |s| s.body_mut().run_count = 0,
            vec!["runCount"],
        ),
    ];
    for (what, trigger, status, runs, edit, changed) in cases {
        let over = after(done("bypassPermissions", trigger.clone(), status, runs), &agent(), edit);
        assert!(is_waiting(&over), "{what} by a session");
        assert_eq!(waits_for(&over), changed, "{what}");
        assert_eq!(over.row.next_run_ms, None, "{what}");
        for (who, permission) in [(person(), "bypassPermissions"), (agent(), "plan"), (person(), "plan")] {
            let over = after(done(permission, trigger.clone(), status, runs), &who, edit);
            assert!(!is_waiting(&over), "{what} by {who:?}, {permission}");
        }
        let left = after(done("bypassPermissions", trigger, status, runs), &agent(), |s| {
            with_start(s, |start| start.title = Optional(Some("t".into())))
        });
        assert!(!is_waiting(&left), "{what}: another change leaves it done");
    }

    // One that was done while it waited, and is switched on by a session.
    let mut waiting = after(approved(), &agent(), |s| with_start(s, |start| start.prompt = "other".into()));
    waiting.body_mut().run_count = 1;
    conclude(&mut waiting, ScheduleStatus::Completed, now);
    let over = after(waiting, &agent(), on);
    assert_eq!(waits_for(&over), ["prompt", "state", "runCount"]);
}

/// A task that leaves its mode to the CLI may run with any: where a session
/// changes one, it waits.
#[test]
fn a_task_that_leaves_its_permission_to_the_cli_counts_as_dangerous() {
    let changed = after(task("t", DAILY, "/w"), &agent(), |s| with_start(s, |start| start.prompt = "other".into()));
    assert_eq!(waits_for(&changed), ["prompt"]);
    let safe = after(task("t", DAILY, "/w"), &agent(), |s| {
        with_start(s, |start| {
            start.prompt = "other".into();
            start.permission = Nullable(Some("plan".into()));
        });
    });
    assert!(!is_waiting(&safe), "one that names a safe mode does not");
}

/// Nothing a person writes lets a waiting schedule go, but a safe permission;
/// and to one who switches it on it says why it stays off.
#[test]
fn only_an_approval_or_a_safe_permission_lets_a_waiting_one_go() {
    let waiting = after(approved(), &agent(), |s| with_start(s, |start| start.prompt = "other".into()));
    let edits: Vec<fn(&mut Stored)> = vec![
        |s| s.body_mut().name = "renamed".into(),
        |s| s.body_mut().set_trigger(&ScheduleTrigger::Cron("30 8 * * *".into())),
        |s| with_start(s, |start| start.prompt = "mine".into()),
        |s| with_start(s, |start| start.permission = Nullable(Some("yolo".into()))),
        |_| {},
    ];
    for writer in [person(), agent()] {
        for (n, edit) in edits.iter().enumerate() {
            let still = after(waiting.clone(), &writer, edit);
            assert_eq!(still.status(), Some(ScheduleStatus::NeedsApproval), "edit {n} by {writer:?}");
            assert_eq!(still.row.next_run_ms, None);
        }
        let safe = after(waiting.clone(), &writer, |s| {
            with_start(s, |start| start.permission = Nullable(Some("plan".into())));
        });
        assert_eq!(safe.status(), Some(ScheduleStatus::Active), "made safe by {writer:?}");
        assert!(safe.row.next_run_ms.is_some(), "it has its next time at once");
        assert!(safe.body.expect("a body").approval.is_none());
    }

    let on = |writer: &Writer, stored: &mut Stored| {
        by(writer, SystemTime::now()).change(stored, true, |stored| {
            crate::schedule::switch(stored, true, 1);
            Ok(Some(()))
        })
    };
    let refused = on(&person(), &mut waiting.clone()).expect_err("refused");
    assert_eq!(refused.status().as_u16(), 409);
    assert!(
        refused.body()["error"].as_str().expect("words").contains("waiting for approval"),
        "{:?}",
        refused.body()
    );
}

/// Switching a waiting schedule off and on again only says what it is once it
/// is approved, and what it waits for adds up.
#[test]
fn a_session_cannot_pause_its_way_past_an_approval() {
    let now = SystemTime::now();
    let mut stored = after(approved(), &agent(), |s| with_start(s, |start| start.prompt = "other".into()));
    for (enabled, then) in [(false, ScheduleStatus::Paused), (true, ScheduleStatus::Active)] {
        by(&agent(), now)
            .change(&mut stored, enabled, |stored| {
                crate::schedule::switch(stored, enabled, ms(now));
                Ok(Some(()))
            })
            .expect("not refused");
        assert_eq!(stored.status(), Some(ScheduleStatus::NeedsApproval), "{enabled}");
        assert_eq!(
            stored.body.as_ref().and_then(|body| body.approval.as_ref()).map(|approval| approval.then),
            Some(then)
        );
    }
    let stored = after(stored, &agent(), |s| s.body_mut().name = "renamed".into());
    assert_eq!(waits_for(&stored), ["prompt", "name"], "both are what a person has to look at");

    // Its count reached while it waited: it is done once it is approved.
    let mut done = stored;
    conclude(&mut done, ScheduleStatus::Completed, now);
    assert_eq!(done.status(), Some(ScheduleStatus::NeedsApproval));
    let read = seen(&done);
    assert_eq!(approve(&mut done, &read, now).expect("approved"), ScheduleApprovedRun::Never);
    assert_eq!(done.status(), Some(ScheduleStatus::Completed));
}

/// An approval is of the schedule as it was read, once, and says what becomes
/// of a time that went by.
#[test]
fn an_approval_is_of_what_was_read() {
    let now = SystemTime::now();
    let waiting = after(approved(), &agent(), |s| with_start(s, |start| start.prompt = "other".into()));
    let read = seen(&waiting);
    let mut changed = waiting.clone();
    let last = SystemTime::UNIX_EPOCH + Duration::from_millis(ms_of(&read).expect("a time").unsigned_abs());
    for clock in [last, last - Duration::from_secs(60)] {
        let before = seen(&changed);
        by(&agent(), clock)
            .change(&mut changed, false, |stored| {
                with_start(stored, |start| start.prompt.push_str(", worse"));
                Ok(Some(()))
            })
            .expect("not refused");
        assert!(
            ms_of(&seen(&changed)) > ms_of(&before),
            "told apart in the same millisecond, and with a clock set back"
        );
    }
    let refused = approve(&mut changed.clone(), &read, now).expect_err("refused");
    assert_eq!(refused.status().as_u16(), 409);
    for stale in ["", "not a time"] {
        assert!(approve(&mut waiting.clone(), stale, now).is_err(), "{stale:?}");
    }

    let mut stored = waiting;
    assert_eq!(approve(&mut stored, &read, now).expect("approved"), ScheduleApprovedRun::Scheduled);
    assert_eq!(stored.status(), Some(ScheduleStatus::Active));
    assert!(stored.row.next_run_ms.is_some_and(|next| next > ms(now)));
    let read = seen(&stored);
    let twice = approve(&mut stored, &read, now).expect_err("nothing waits");
    assert_eq!(twice.status().as_u16(), 409);

    let late = |ago: u64, missed, status| {
        let at = ScheduleTrigger::At(iso8601(now - Duration::from_secs(ago)));
        let mut stored = schedule("s", at, start(Some("yolo"), |_| {}), status);
        stored.body_mut().missed = Some(missed);
        by(&agent(), now).created(&mut stored);
        let read = seen(&stored);
        approve(&mut stored, &read, now).expect("approved")
    };
    use crate::schedule::model::ScheduleMissed::{RunOnce, Skip};
    assert_eq!(late(3600, RunOnce, ScheduleStatus::Active), ScheduleApprovedRun::Now);
    assert_eq!(late(3600, Skip, ScheduleStatus::Active), ScheduleApprovedRun::Missed);
    assert_eq!(late(3600, RunOnce, ScheduleStatus::Paused), ScheduleApprovedRun::Never);
}

/// A waiting schedule never comes due, whichever of its two signs is there.
#[tokio::test]
async fn a_waiting_schedule_does_not_run() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = testing::state(dir.path());
    let db = store::db(&state.paths);
    let now = SystemTime::now();
    let mut whole = approved();
    by(&agent(), now).created(&mut whole);
    let mut no_state = whole.clone();
    no_state.row.id = "no-state".into();
    no_state.row.state = ScheduleStatus::Active.as_str().into();
    let mut no_reason = whole.clone();
    no_reason.row.id = "no-reason".into();
    no_reason.body_mut().approval = None;
    for mut stored in [whole, no_state, no_reason] {
        stored.row.next_run_ms = Some(ms(now));
        testing::put(&db, stored);
    }
    let rows = || db.schedules_read(|s| s.all()).expect("read");
    let before = rows();
    assert!(runner::claim_due(&db, now).expect("a tick").is_empty());
    runner::boot(&db, now);
    assert!(runner::claim_due(&db, now).expect("a tick").is_empty());
    assert_eq!(rows(), before, "nor is its time taken to have passed");
    for row in before {
        assert!(runner::run_now(&state, &Stored::from_row(row)).await.is_none(), "nor by hand");
    }
    let listed = store::list(&db).expect("list");
    assert_eq!((listed.schedules.len(), listed.unsupported.len()), (3, 0), "they are shown");
}

/// An approved task that an older binary would run has its row there taken
/// away with the write that makes it wait, so that neither a rollback runs it
/// nor the next start takes the missing row for a deletion.
#[test]
fn a_waiting_task_has_no_row_for_an_older_binary() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = store::db(&testing::state(dir.path()).paths);
    let mut approved = task("t", DAILY, "/w");
    with_start(&mut approved, |start| start.permission = Nullable(Some("bypassPermissions".into())));
    testing::put(&db, approved);
    let rows = |db: &Db| db.schedules_read(|s| Ok(s.legacy_rows()?.len())).expect("read");
    assert_eq!(rows(&db), 1);

    store::update(&db, "t", |stored| {
        by(&agent(), SystemTime::now())
            .change(stored, false, |stored| {
                with_start(stored, |start| start.prompt = "other".into());
                Ok(Some(()))
            })
            .map(|_| Some(()))
            .map_err(|_| Refused::Full)
    })
    .expect("write")
    .expect("changed");
    assert_eq!(rows(&db), 0);
    let waiting = testing::get(&db, "t");
    assert!(is_waiting(&waiting));
    assert!(!waiting.body.as_ref().expect("a body").mirrored);

    let done = crate::schedule::legacy::reconcile(&db).expect("the next start");
    assert_eq!(done, crate::schedule::legacy::Reconciled::default());
    assert_eq!(testing::get(&db, "t").row, waiting.row);

    let read = seen(&waiting);
    store::update(&db, "t", |stored| {
        approve(stored, &read, SystemTime::now()).map(Some).map_err(|_| Refused::Full)
    })
    .expect("write")
    .expect("approved");
    assert_eq!(rows(&db), 1, "approved, it is one an older binary runs the same");
}
