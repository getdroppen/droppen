//! Who hears that the runs of a schedule fail, how often, and what becomes of a
//! notice nobody takes; and what archiving a session leaves of the schedules
//! that go to it.

use super::scheduled_messages::{archived, busy, by_a_person, daily, due, got, person, send, with_target, worked_off};
use super::schedules::{audited, create, id_of, refused, run, update};
use super::*;

use serde_json::json;

use crate::schedule::model::{ScheduleRun, ScheduleRunStatus, ScheduleStatus};
use crate::schedule::{api, store as schedules, testing, ScheduleState};

/// A daily schedule that starts a session in `cwd` and tells `session` of its
/// failures.
fn telling(session: &str, action: Value) -> Value {
    let mut body = daily(action);
    body["notifyOnFailure"] = json!(session);
    body
}

/// Start a session in `cwd`.
fn start(cwd: &str) -> Value {
    json!({"cwd": cwd, "prompt": "go"})
}

/// The time of schedule `id` comes now.
async fn comes(state: &ScheduleState, id: &str) -> ScheduleRun {
    due(state, id, Duration::ZERO).await
}

/// What stands in the `<error>` of a notice.
fn error_in(notice: &str) -> &str {
    let (_, rest) = notice.split_once("<error>").expect("an error");
    rest.split_once("</error>").expect("its end").0
}

/// The session hears of it when the runs begin to fail and when the reason is
/// another, and again after a run that worked; the phone hears of each. None
/// of that is a change of the schedule.
#[tokio::test]
async fn a_session_hears_when_runs_begin_to_fail() {
    let (dir, state, cfg, _) = with_target();
    let phone = testing::phone(&state).await;
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).expect("a directory");
    let made = create(&state, telling(" self ", start(&work.to_string_lossy()))).await.expect("created");
    let id = id_of(&made);
    assert_eq!(made["notifyOnFailure"], "claude/boss");
    let stored = || testing::get(&schedules::db(&state.paths), &id).body.expect("a body");
    assert_eq!(stored().ignorable, ["notifyOnFailure", "createdBy", "createKey"]);

    cfg.lock().unwrap().fail_start = true;
    let failed = comes(&state, &id).await;
    assert_eq!((failed.status, &failed.warning.0), (ScheduleRunStatus::Failed, &None));
    let why = failed.error.0.expect("why");
    assert_eq!(
        got(&cfg, "boss"),
        [format!(
            "<cross-session-message from=\"droppen\" from-name=\"Droppen\" kind=\"schedule_failure\" created-by=\"schedule/{id}\" schedule=\"{id}\" schedule-name=\"check\" run=\"{}\" trigger=\"timer\" scheduled-for=\"{}\" late-by=\"0s\">\n\nA run of this schedule could not start its session or send its message. The runs after it that fail for the same reason are not told, until one has worked.\n<error>{why}</error>\n</cross-session-message>",
            failed.run_id, failed.scheduled_for
        )]
    );
    let sent = audited(&state, &id);
    assert!(sent.iter().all(|(_, action, _)| action == "create_schedule"), "{sent:?}");
    let notices = store::list_audit(&state.paths, Some("claude/boss"), 10);
    assert_eq!(
        notices
            .iter()
            .map(|row| (row.caller_ref.clone(), row.action.clone(), row.summary.clone()))
            .collect::<Vec<_>>(),
        [(
            format!("schedule/{id}"),
            "send_message".to_string(),
            format!(
                "sent a schedule's failure notice (status=delivered, run={}, trigger=timer)",
                failed.run_id
            )
        )]
    );

    // For the same reason, and then for another.
    assert_eq!(comes(&state, &id).await.status, ScheduleRunStatus::Failed);
    assert_eq!(got(&cfg, "boss").len(), 1);
    std::fs::remove_dir(&work).expect("removed");
    let gone = comes(&state, &id).await.error.0.expect("why");
    assert!(gone != why, "{gone}");
    assert_eq!((got(&cfg, "boss").len(), error_in(&got(&cfg, "boss")[1])), (2, gone.as_str()));
    assert_eq!(stored().ignorable, ["notifyOnFailure", "createdBy", "createKey", "toldFailure"]);

    // It works, which nobody is told, and fails as it did last.
    std::fs::create_dir_all(&work).expect("a directory");
    cfg.lock().unwrap().fail_start = false;
    assert_eq!(comes(&state, &id).await.status, ScheduleRunStatus::Started);
    assert_eq!((got(&cfg, "boss").len(), stored().parties.told_failure), (2, None));
    std::fs::remove_dir(&work).expect("removed");
    comes(&state, &id).await;
    assert_eq!(got(&cfg, "boss").len(), 3);

    assert_eq!(phone.lock().unwrap().len(), 3, "each failure, as far as its own limit goes");
    assert_eq!(stored().updated_at, made["updatedAt"].as_str().expect("a time"));
}

/// A run by hand tells nobody, and one that works ends the trouble; a run that
/// was skipped does neither.
#[tokio::test]
async fn a_run_by_hand_tells_nobody_and_a_skipped_one_changes_nothing() {
    let (_dir, state, cfg, _) = with_target();
    let mut action = send("claude/target", "hi");
    action["ifBusy"] = json!("skip");
    let id = id_of(&create(&state, telling("self", action)).await.expect("created"));
    let other = id_of(&create(&state, daily(send("claude/target", "first"))).await.expect("created"));
    let told = || got(&cfg, "boss").len();

    archived(&cfg, "target", true);
    assert_eq!(run(&state, &id).await.expect("a run")["status"], "failed");
    assert_eq!(told(), 0);
    comes(&state, &id).await;
    assert_eq!(told(), 1, "and nobody had been told by then");

    archived(&cfg, "target", false);
    busy(&cfg, "target", true);
    assert_eq!(comes(&state, &other).await.status, ScheduleRunStatus::Queued);
    assert_eq!(comes(&state, &id).await.status, ScheduleRunStatus::SkippedBusy);
    archived(&cfg, "target", true);
    comes(&state, &id).await;
    assert_eq!(told(), 1, "a skipped run says nothing either way");

    archived(&cfg, "target", false);
    worked_off(&cfg, "target");
    assert_eq!(run(&state, &id).await.expect("a run")["status"], "delivered");
    archived(&cfg, "target", true);
    comes(&state, &id).await;
    assert_eq!(told(), 2);
}

/// A session started for one that is archived has its schedule's session told,
/// once, that it was started all the same.
#[tokio::test]
async fn an_archived_report_to_is_told_too() {
    let (_dir, state, cfg, cwd) = with_target();
    let mut action = start(&cwd);
    action["reportTo"] = json!("claude/target");
    let id = id_of(&create(&state, telling("self", action)).await.expect("created"));
    assert_eq!(comes(&state, &id).await.warning.0, None);
    archived(&cfg, "target", true);
    let started = comes(&state, &id).await;
    assert_eq!(started.status, ScheduleRunStatus::Started);
    let why = started.warning.0.expect("a warning");
    comes(&state, &id).await;
    let [notice] = got(&cfg, "boss").try_into().expect("one notice");
    assert!(
        notice.contains("\n\nA run of this schedule started its session, but not all is well with it. "),
        "{notice}"
    );
    assert_eq!(error_in(&notice), why);

    // Nobody to tell: what was wrong with the run stays, and so does this.
    archived(&cfg, "boss", true);
    let other = json!({"notifyOnFailure": "claude/next"});
    let refusal = api::update(&state, &person(), &id, serde_json::from_value(other).expect("a patch"), None).await;
    refused(&refusal.expect_err("not there"), 404, "claude/next");
    let id = id_of(
        &serde_json::to_value(
            by_a_person(
                &state,
                daily(json!({"kind": "start_session", "source": "claude", "cwd": cwd, "prompt": "go", "reportTo": "claude/target"})),
            )
            .await,
        )
        .expect("json"),
    );
    archived(&cfg, "boss", false);
    api::update(
        &state,
        &person(),
        &id,
        serde_json::from_value(json!({"notifyOnFailure": "claude/boss"})).expect("a patch"),
        None,
    )
    .await
    .expect("changed");
    archived(&cfg, "boss", true);
    let started = comes(&state, &id).await;
    assert_eq!(started.status, ScheduleRunStatus::Started);
    assert_eq!(
        started.warning.0.expect("a warning"),
        format!("{why}; claude/boss was to be told of this and was not: the session claude/boss is archived")
    );
}

/// A notice that is not delivered is written into the run and goes nowhere
/// else; the next run that fails tries again.
#[tokio::test]
async fn a_notice_nobody_takes_is_written_into_the_run() {
    let (dir, state, cfg, cwd) = with_target();
    add_session(dir.path(), &cfg, "other", SessionScope::Owned, &cwd);
    let id = id_of(
        &create(&state, telling("claude/other", send("claude/target", "hi")))
            .await
            .expect("created"),
    );
    archived(&cfg, "target", true);
    archived(&cfg, "other", true);
    let failed = comes(&state, &id).await;
    let warning = failed.warning.0.clone().expect("a warning");
    assert_eq!(
        warning,
        "claude/other was to be told of this and was not: the session claude/other is archived"
    );
    let runs = schedules::runs(&schedules::db(&state.paths), &id, None, 10).expect("runs");
    assert_eq!(runs, [failed], "as it is on record");
    let all = cfg.lock().unwrap().delivered_texts.clone();
    assert!(all.is_empty(), "{all:?}");

    archived(&cfg, "other", false);
    assert_eq!(comes(&state, &id).await.warning.0, None);
    assert_eq!(got(&cfg, "other").len(), 1);
    comes(&state, &id).await;
    assert_eq!(got(&cfg, "other").len(), 1);

    // One that fails at the last step is one that was not delivered.
    update(&state, &id, json!({"notifyOnFailure": "self"})).await.expect("changed");
    cfg.lock().unwrap().fail_send = true;
    let warning = comes(&state, &id).await.warning.0.expect("a warning");
    assert!(
        warning.starts_with("claude/boss was to be told") && warning.contains("simulated send failure"),
        "{warning}"
    );
}

/// A notice that fails late, when its session took long to start, takes nothing
/// back that was told meanwhile: another session, or for another reason.
#[tokio::test]
async fn a_notice_that_fails_late_leaves_what_was_told_since() {
    for another_session in [true, false] {
        let (dir, state, cfg, _) = with_target();
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).expect("a directory");
        let id = id_of(&create(&state, telling("self", start(&work.to_string_lossy()))).await.expect("created"));
        cfg.lock().unwrap().fail_start = true;
        let (begins, begun) = tokio::sync::oneshot::channel();
        let (release, released) = tokio::sync::oneshot::channel();
        cfg.lock()
            .unwrap()
            .send_gates
            .insert((Source::Claude, "boss".to_string()), (begins, released));
        let late = tokio::spawn({
            let (state, id) = (state.clone(), id.clone());
            async move { comes(&state, &id).await }
        });
        let begun = tokio::time::timeout(Duration::from_secs(20), begun).await;
        begun.expect("the first notice is on its way").expect("open");

        let hears = match another_session {
            true => {
                update(&state, &id, json!({"notifyOnFailure": "claude/target"})).await.expect("changed");
                "target"
            }
            false => {
                std::fs::remove_dir(&work).expect("removed");
                "boss"
            }
        };
        assert_eq!(comes(&state, &id).await.warning.0, None);
        assert_eq!(got(&cfg, hears).len(), 1);

        cfg.lock().unwrap().fail_send = true;
        release.send(()).expect("waiting");
        let warning = late.await.expect("a run").warning.0.expect("a warning");
        assert!(warning.starts_with("claude/boss was to be told of this and was not"), "{warning}");
        cfg.lock().unwrap().fail_send = false;
        assert_eq!(comes(&state, &id).await.warning.0, None);
        assert_eq!(got(&cfg, hears).len(), 1, "told already, another session: {another_session}");
    }
}

/// A notice counts toward the hour of the session it goes to, like any message
/// of a schedule, and is no hop of anybody's.
#[tokio::test]
async fn a_notice_keeps_to_the_limits_of_a_message() {
    let (_dir, state, cfg, _) = with_target();
    state.drive.agents.set_limits(crate::agents::AgentsLimits {
        max_scheduled_messages_per_hour: Some(1),
        ..state.drive.agents.limits()
    });
    let mut ids = Vec::new();
    for _ in 0..2 {
        ids.push(id_of(
            &create(&state, telling("self", send("claude/target", "hi"))).await.expect("created"),
        ));
    }
    archived(&cfg, "target", true);
    assert_eq!(comes(&state, &ids[0]).await.warning.0, None);
    let warning = comes(&state, &ids[1]).await.warning.0.expect("a warning");
    assert!(warning.contains("(1/hour)") && warning.contains("claude/boss"), "{warning}");
    assert_eq!(got(&cfg, "boss").len(), 1);
    assert_eq!(state.drive.agents.hop_for("claude/boss"), None);
}

/// Whom failures are told to is checked as a message's session is, stored as a
/// ref, and can be another session or none; a new one has been told nothing.
#[tokio::test]
async fn whom_failures_are_told_to_is_checked_and_can_be_changed() {
    let (dir, state, cfg, cwd) = with_target();
    add_session_full(
        dir.path(),
        &cfg,
        Source::Claude,
        "named",
        SessionScope::Owned,
        &cwd,
        Some("night-watch"),
        SessionStatus::Idle,
        "2026-10-10T01:00:00.000Z",
    );
    add_session(dir.path(), &cfg, "external", SessionScope::External, &cwd);
    add_session(dir.path(), &cfg, "old", SessionScope::Owned, &cwd);
    archived(&cfg, "old", true);
    for (who, status, says) in [
        ("claude/nobody", 404, "claude/nobody"),
        ("nobody", 404, "nobody"),
        ("claude/external", 404, "claude/external"),
        ("claude/old", 409, "is archived"),
    ] {
        refused(&create(&state, telling(who, start(&cwd))).await.expect_err(who), status, says);
    }
    let made = create(&state, telling("  ", start(&cwd))).await.expect("created");
    assert_eq!(made["notifyOnFailure"], Value::Null);
    let id = id_of(&made);
    let changed = |to: Value| {
        let (state, id) = (state.clone(), id.clone());
        async move { update(&state, &id, json!({"notifyOnFailure": to})).await.expect("changed")["notifyOnFailure"].clone() }
    };
    refused(
        &update(&state, &id, json!({"notifyOnFailure": "claude/old"})).await.expect_err("archived"),
        409,
        "is archived",
    );
    assert_eq!(changed(json!("@night-watch")).await, "claude/named");
    assert!(audited(&state, &id).last().expect("a row").2.contains("changed notifyOnFailure "));

    cfg.lock().unwrap().fail_start = true;
    comes(&state, &id).await;
    assert_eq!(got(&cfg, "named").len(), 1);
    assert_eq!(changed(json!("claude/named")).await, "claude/named", "as it was");
    comes(&state, &id).await;
    assert_eq!(got(&cfg, "named").len(), 1);
    assert_eq!(changed(json!("self")).await, "claude/boss");
    comes(&state, &id).await;
    assert_eq!((got(&cfg, "named").len(), got(&cfg, "boss").len()), (1, 1));
    assert_eq!(changed(Value::Null).await, Value::Null);
    comes(&state, &id).await;
    assert_eq!((got(&cfg, "named").len(), got(&cfg, "boss").len()), (1, 1));
    let body = testing::get(&schedules::db(&state.paths), &id).body.expect("a body");
    assert_eq!((body.parties.notify_on_failure, body.parties.told_failure), (None, None));
    assert_eq!(body.ignorable, ["createdBy", "createKey"]);
}

/// Whoever archives a session is told which schedules still go to it: with
/// their messages, the receipts of what they start or word of their failures.
/// Those that do not run, or will not once approved, are not among them, and
/// all of them stay as they are.
#[tokio::test]
async fn archiving_a_session_names_the_schedules_that_still_go_to_it() {
    let (dir, state, cfg, cwd) = with_target();
    add_session(dir.path(), &cfg, "other", SessionScope::Owned, &cwd);
    let archive = |target: &str| {
        let body = ArchiveAgentSessionBody {
            target: target.to_string(),
            reason: "done".to_string(),
            force: false,
        };
        let state = DriveState {
            paths: state.paths.clone(),
            drive: state.drive.clone(),
            global: state.global.clone(),
            refresh: droppen_http::refresh::Refresh::new(state.global.clone()),
        };
        async move {
            let answer = archive_agent_session(State(state), caller_of("boss"), ApiJson(body)).await;
            answer.map(|answer| serde_json::to_value(answer.0).expect("json"))
        }
    };
    let reporting = |permission: &str| json!({"cwd": cwd, "prompt": "go", "reportTo": "claude/target", "permission": permission});
    let mut there = Vec::new();
    for (name, stays, body) in [
        ("its message", true, daily(send("claude/target", "hi"))),
        ("a receipt", true, daily(reporting("plan"))),
        ("a notice", true, telling("claude/target", start(&cwd))),
        ("waits", true, daily(reporting("bypassPermissions"))),
        ("waits, off", false, daily(reporting("bypassPermissions"))),
        ("off", false, daily(send("claude/target", "hi"))),
        ("another's", false, telling("claude/boss", send("claude/other", "hi"))),
        ("nobody's", false, daily(start(&cwd))),
    ] {
        let mut body = body;
        body["name"] = json!(name);
        body["enabled"] = json!(!name.ends_with("off"));
        let made = create(&state, body).await.expect(name);
        assert_eq!(made["state"] == "needs_approval", name.starts_with("waits"), "{name}: {made}");
        if stays {
            there.push(json!({"id": made["id"], "name": name}));
        }
    }
    let states = || {
        let all = schedules::list(&schedules::db(&state.paths)).expect("a list").schedules;
        all.into_iter()
            .map(|schedule| (schedule.name, schedule.state, schedule.updated_at))
            .collect::<Vec<_>>()
    };
    let before = states();

    busy(&cfg, "target", true);
    assert_eq!(archive("claude/target").await.expect_err("busy").status(), StatusCode::CONFLICT);
    busy(&cfg, "target", false);
    let answer = archive("claude/target").await.expect("archived");
    assert_eq!((&answer["archived"], &answer["schedulesTargetingSession"]), (&json!(true), &json!(there)));
    assert_eq!(states(), before);
    assert!(before.iter().any(|(_, state, _)| *state == ScheduleStatus::Active));

    let none = archive("claude/other").await.expect("archived");
    assert_eq!(none["schedulesTargetingSession"][0]["name"], "another's");
    let id = id_of(&none["schedulesTargetingSession"][0]);
    archived(&cfg, "other", false);
    update(&state, &id, json!({"enabled": false})).await.expect("switched off");
    let none = archive("claude/other").await.expect("archived");
    assert_eq!(none.get("schedulesTargetingSession"), None, "left out when there are none");
}
