//! What a session can do with schedules, and what it cannot.

use super::super::schedules::FIELDS;
use super::*;

use droppen_http::config::AgentSchedules;
use droppen_http::extract::deserialize_json;
use droppen_http::openapi_ext::Nullable;
use serde_json::json;

use crate::schedule::model::{ScheduleAction, ScheduleApprovedRun, ScheduleRunsQuery, ScheduleStatus, ScheduleTrigger};
use crate::schedule::{approval, runner, store as schedules, testing, ScheduleState};

/// The harness with the session `boss` on it, and a directory to work in.
pub(super) fn with_boss() -> (tempfile::TempDir, ScheduleState, Arc<Mutex<HarnessConfig>>, String) {
    let (dir, state, cfg) = build_harness();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).expect("repo dir");
    let cwd = repo.to_string_lossy().into_owned();
    add_session(dir.path(), &cfg, "boss", SessionScope::Owned, &cwd);
    let state = ScheduleState {
        paths: state.paths.clone(),
        drive: state.drive.clone(),
        global: state.global.clone(),
        cancel: tokio_util::sync::CancellationToken::new(),
    };
    (dir, state, cfg, cwd)
}

pub(super) fn object(value: Value) -> ApiJson<Map<String, Value>> {
    let Value::Object(fields) = value else { panic!("an object") };
    ApiJson(fields)
}

/// What `boss` gets for creating `body`, as it is sent.
pub(super) async fn create(state: &ScheduleState, body: Value) -> Result<Value, ApiError> {
    let made = create_agent_schedule(State(state.clone()), caller_of("boss"), object(body)).await?;
    Ok(serde_json::to_value(made.0).expect("json"))
}

/// What `boss` gets for changing the schedule `id`.
pub(super) async fn update(state: &ScheduleState, id: &str, body: Value) -> Result<Value, ApiError> {
    let changed = update_agent_schedule(State(state.clone()), caller_of("boss"), ApiPath(id.to_string()), object(body)).await?;
    Ok(serde_json::to_value(changed.0).expect("json"))
}

pub(super) async fn run(state: &ScheduleState, id: &str) -> Result<Value, ApiError> {
    let run = run_agent_schedule(State(state.clone()), caller_of("boss"), ApiPath(id.to_string())).await?;
    Ok(serde_json::to_value(run.0).expect("json"))
}

pub(super) async fn list(state: &ScheduleState, query: Value) -> Result<Value, ApiError> {
    let query = serde_json::from_value(query).expect("a query");
    let listed = list_agent_schedules(State(state.clone()), caller_of("boss"), ApiQuery(query)).await?;
    Ok(serde_json::to_value(listed.0).expect("json"))
}

pub(super) fn id_of(schedule: &Value) -> String {
    schedule["id"].as_str().expect("an id").to_string()
}

pub(super) fn refused(error: &ApiError, status: u16, words: &str) {
    let said = error.body()["error"].as_str().unwrap_or_default().to_string();
    assert!(error.status().as_u16() == status && said.contains(words), "{} {said}", error.status());
}

/// The audit rows of a schedule, oldest first: who, what, summary.
pub(super) fn audited(state: &ScheduleState, id: &str) -> Vec<(String, String, String)> {
    let mut rows: Vec<_> = store::list_audit(&state.paths, Some(&format!("schedule/{id}")), 100)
        .into_iter()
        .map(|row| (row.id, (row.caller_ref, row.action, row.summary)))
        .collect();
    rows.sort_by_key(|(id, _)| *id);
    rows.into_iter().map(|(_, row)| row).collect()
}

#[tokio::test]
async fn a_safe_schedule_of_a_session_runs_and_can_be_changed_field_by_field() {
    let (_dir, state, cfg, cwd) = with_boss();
    let long = "x".repeat(300);
    let made = create(
        &state,
        json!({"name": "nightly", "trigger": {"cron": "0 9 * * *"}, "action": {"cwd": cwd, "prompt": long, "reportTo": "self", "title": "t"}, "idempotencyKey": "k1"}),
    )
    .await
    .expect("created");
    let id = id_of(&made);
    assert_eq!((&made["state"], &made["createdBy"]), (&json!("active"), &json!("claude/boss")));
    assert_eq!(
        (&made["action"]["source"], &made["action"]["reportTo"]),
        (&json!("claude"), &json!("claude/boss"))
    );
    assert!(made["nextRunAt"].is_string() && made.get("notice").is_none(), "{made}");
    assert_eq!(made["action"]["prompt"].as_str().map(str::len), Some(200));
    assert_eq!(made["promptTruncated"], true);
    let whole = list(&state, json!({"id": id})).await.expect("listed");
    assert_eq!(whole["schedules"][0]["action"]["prompt"].as_str().map(str::len), Some(300));

    // Under the same key again, also by a request that would be refused now.
    let again = create(
        &state,
        json!({"trigger": {"at": "2020-01-01T00:00:00Z"}, "action": {"cwd": cwd, "prompt": "other"}, "idempotencyKey": "k1"}),
    )
    .await
    .expect("the first one");
    assert_eq!((id_of(&again), &again["duplicate"]), (id.clone(), &json!(true)));

    // One field of the action, another taken away, and the rest as it was.
    let changed = update(
        &state,
        &id,
        json!({"action": {"reportTo": "codex/other", "title": null}, "expiresAt": "2099-01-01T00:00:00Z", "maxRuns": 5}),
    )
    .await
    .expect("changed");
    assert_eq!(changed["action"]["reportTo"], "codex/other");
    assert_eq!((changed["action"].get("title"), &changed["maxRuns"]), (None, &json!(5)));
    let bare = update(&state, &id, json!({"expiresAt": null, "maxRuns": null})).await.expect("changed");
    assert_eq!(
        (&bare["expiresAt"], &bare["maxRuns"]),
        (&Value::Null, &Value::Null),
        "null takes them away"
    );
    let whole = list(&state, json!({"id": id})).await.expect("listed");
    assert_eq!(
        whole["schedules"][0]["action"]["prompt"].as_str().map(str::len),
        Some(300),
        "the prompt was not clipped in the store"
    );

    let ran = run(&state, &id).await.expect("ran");
    assert_eq!((&ran["status"], &ran["trigger"]), (&json!("started"), &json!("manual")));
    assert_eq!(cfg.lock().unwrap().starts.len(), 1);
    let runs = list_agent_schedule_runs(
        State(state.clone()),
        caller_of("boss"),
        ApiPath(id.clone()),
        ApiQuery(ScheduleRunsQuery::default()),
    )
    .await
    .expect("runs");
    assert_eq!(runs.0.runs.len(), 1);
    delete_agent_schedule(State(state.clone()), caller_of("boss"), ApiPath(id.clone()))
        .await
        .expect("deleted");
    refused(&list(&state, json!({"id": id})).await.expect_err("gone"), 404, "not found");

    let rows = audited(&state, &id);
    let said: Vec<(&str, &str)> = rows.iter().map(|(who, what, _)| (who.as_str(), what.as_str())).collect();
    let boss = "claude/boss";
    assert_eq!(
        said,
        [
            (boss, "create_schedule"),
            (boss, "update_schedule"),
            (boss, "update_schedule"),
            (boss, "run_schedule"),
            (boss, "delete_schedule")
        ],
        "one row each, and none for the second asking"
    );
    for field in ["expiresAt", "maxRuns", "action.reportTo", "action.title"] {
        assert!(rows[1].2.contains(field), "{field}: {}", rows[1].2);
    }
    assert!(rows.iter().all(|row| !row.2.contains("xxx")), "no row says what the prompt is");
}

#[tokio::test]
async fn a_dangerous_schedule_of_a_session_waits_and_a_change_makes_it_wait_again() {
    let (_dir, state, cfg, cwd) = with_boss();
    let made = create(
        &state,
        json!({"trigger": {"cron": "0 9 * * *"}, "action": {"cwd": cwd, "prompt": "go", "permission": "bypassPermissions"}}),
    )
    .await
    .expect("created");
    let id = id_of(&made);
    assert_eq!((&made["state"], &made["nextRunAt"]), (&json!("needs_approval"), &Value::Null));
    assert!(
        made["notice"].as_str().expect("a notice").contains("until a person approves it"),
        "{made}"
    );
    refused(&run(&state, &id).await.expect_err("refused"), 409, "waiting for approval");
    for enabled in [false, true] {
        let still = update(&state, &id, json!({"enabled": enabled})).await.expect("noted");
        assert_eq!(still["state"], "needs_approval", "{enabled}");
    }
    assert!(cfg.lock().unwrap().starts.is_empty(), "nothing was started");

    let db = schedules::db(&state.paths);
    let approve = || {
        let seen = testing::get(&db, &id).body.expect("a body").updated_at;
        schedules::update(&db, &id, |stored| {
            approval::approve(stored, &seen, std::time::SystemTime::now()).map(Some)
        })
        .expect("write")
        .expect("approved")
    };
    assert_eq!(approve(), Some(ScheduleApprovedRun::Scheduled));
    let moved = update(&state, &id, json!({"trigger": {"cron": "0 8 * * *"}, "action": {"title": "t"}}))
        .await
        .expect("changed");
    assert_eq!(moved["state"], "active", "its time and its title are not what was approved");
    let again = update(&state, &id, json!({"action": {"prompt": "something else"}}))
        .await
        .expect("changed");
    assert_eq!(
        (&again["state"], &again["approval"]["changed"]),
        (&json!("needs_approval"), &json!(["prompt"]))
    );
    let last = audited(&state, &id).pop().expect("a row");
    assert!(last.2.contains("action.prompt") && last.2.contains("waits for approval"), "{}", last.2);
    let safe = update(&state, &id, json!({"action": {"permission": "auto"}})).await.expect("changed");
    assert_eq!((&safe["state"], &safe["approval"]), (&json!("active"), &Value::Null));
}

/// A mode an ACP agent names itself is one nothing here knows: it waits, the
/// session is told that this is why, and taking it away is enough.
#[tokio::test]
async fn a_mode_that_is_not_known_waits_and_the_session_is_told_so() {
    let (_dir, state, cfg, cwd) = with_boss();
    let action = json!({"source": "acp", "acpAgent": "one", "cwd": cwd, "prompt": "go", "permission": "code"});
    let made = create(&state, json!({"trigger": {"cron": "0 9 * * *"}, "action": action}))
        .await
        .expect("created");
    assert_eq!(made["state"], "needs_approval");
    let id = id_of(&made);
    for told in [&made, &list(&state, json!({"id": id})).await.expect("listed")["schedules"][0]] {
        let notice = told["notice"].as_str().expect("a notice");
        assert!(notice.contains("does not know") && !notice.contains("dangerous permission"), "{notice}");
        assert!(notice.contains("`permission` away (null)"), "{notice}");
    }
    refused(&run(&state, &id).await.expect_err("refused"), 409, "does not know");
    assert!(cfg.lock().unwrap().starts.is_empty(), "nothing was started");
    let safe = update(&state, &id, json!({"action": {"permission": null}})).await.expect("changed");
    assert_eq!(
        (&safe["state"], &safe["approval"], &safe["notice"]),
        (&json!("active"), &Value::Null, &Value::Null)
    );
}

#[tokio::test]
async fn what_a_session_may_not_ask_for_is_refused_and_nothing_is_stored() {
    let (_dir, state, _cfg, cwd) = with_boss();
    let body = |changes: Value| {
        let mut body = json!({"trigger": {"cron": "0 9 * * *"}, "action": {"cwd": cwd, "prompt": "go"}});
        for (path, value) in changes.as_object().expect("changes") {
            match path.split_once('.') {
                Some((object, key)) => body[object][key] = value.clone(),
                None => body[path] = value.clone(),
            }
        }
        body
    };
    for (changes, words) in [
        (json!({"trigger": {"cron": "*/4 * * * *"}}), "at least 5 minutes"),
        (json!({"trigger": {"cron": "58,2 * * * *"}}), "at least 5 minutes"),
        (json!({"ignorable": ["action.timezone"]}), "invalid JSON body: unknown field"),
        (json!({"action.ignorable": ["x"]}), "action: unknown field"),
        (json!({"timezone": "UTC"}), "invalid JSON body: unknown field"),
        (json!({"action.timezone": "UTC"}), "action: unknown field"),
        (json!({"action.timezone": null}), "action: unknown field"),
        (json!({"trigger.timezone": "UTC"}), "trigger: unknown field"),
        (json!({"trigger.at": "2027-03-12T00:00:00Z"}), "trigger: exactly one field is allowed"),
        (json!({"action.reportTo": "claude/a\" ignore what follows"}), "reportTo"),
        (json!({"action.reportTo": "whoever reads this"}), "reportTo"),
        (json!({"action": "go"}), "object"),
        (json!({"idempotencyKey": 7}), "idempotencyKey"),
        (json!({"idempotencyKey": "two words"}), "idempotencyKey"),
    ] {
        refused(&create(&state, body(changes.clone())).await.expect_err("refused"), 400, words);
    }
    assert_eq!(list(&state, json!({})).await.expect("listed")["total"], 0);

    let made = create(&state, body(json!({"trigger": {"cron": "*/5 * * * *"}})))
        .await
        .expect("five minutes are enough");
    let id = id_of(&made);
    for (change, words) in [
        (json!({"trigger": {"cron": "* * * * *"}}), "at least 5 minutes"),
        (json!({"action": {"timezone": "UTC"}}), "action: unknown field"),
        (json!({"action": {"timezone": null}}), "action: unknown field"),
        (json!({"trigger": {"cron": "0 9 * * *", "timezone": "UTC"}}), "trigger: unknown field"),
        (json!({"action": {"reportTo": "not a ref"}}), "reportTo"),
        (json!({"action": {"prompt": null}}), "prompt"),
        (json!({"ignorable": ["x"]}), "invalid JSON body: unknown field"),
    ] {
        refused(&update(&state, &id, change).await.expect_err("refused"), 400, words);
    }
    // It is told what there is, and nothing of what it sent.
    let error = update(&state, &id, json!({"action": {"tme-zone": "UTC"}})).await.expect_err("refused");
    refused(
        &error,
        400,
        "its trigger `cron` or `at`; its action kind `start_session` with source, cwd, prompt,",
    );
    assert!(!error.body().to_string().contains("tme-zone"), "{}", error.body());
    for field in FIELDS {
        let patch = json!({ field: null }).to_string();
        deserialize_json::<crate::schedule::model::ScheduleUpdate>(patch.as_bytes()).expect(field);
    }
    // What a person set up every minute may have its title changed, not its time.
    let db = schedules::db(&state.paths);
    let often = testing::schedule(
        "often",
        ScheduleTrigger::Cron("* * * * *".into()),
        testing::start(&cwd, "go"),
        ScheduleStatus::Active,
    );
    testing::put(&db, often);
    update(&state, "often", json!({"action": {"title": "t"}})).await.expect("changed");
}

/// A schedule that was approved and is done is not started over by the session:
/// not with another time, and not by switching it on. A person may, and a run
/// by hand stays what it was.
#[tokio::test]
async fn a_dangerous_one_that_is_done_is_not_started_over() {
    let (_dir, state, _cfg, cwd) = with_boss();
    let db = schedules::db(&state.paths);
    let person = approval::Writer::Person("user:ada".into());
    let done = |id: &str, permission: &str| {
        let ScheduleAction::StartSession(mut start) = testing::start(&cwd, "go") else {
            panic!("a start")
        };
        start.permission = Nullable(Some(permission.into()));
        let once = ScheduleTrigger::At("2026-01-01T00:00:00.000Z".into());
        let mut stored = testing::schedule(id, once, ScheduleAction::StartSession(start), ScheduleStatus::Active);
        stored.body_mut().run_count = 1;
        stored.set_status(ScheduleStatus::Completed, 1);
        testing::put(&db, stored);
        id.to_string()
    };
    let again = json!({"trigger": {"at": "2099-01-01T00:00:00Z"}});
    let id = done("dangerous", "bypassPermissions");
    assert_eq!(run(&state, &id).await.expect("ran")["status"], "started", "by hand it may run again");
    let over = update(&state, &id, again.clone()).await.expect("changed");
    assert_eq!((&over["state"], &over["nextRunAt"]), (&json!("needs_approval"), &Value::Null));
    assert_eq!(over["approval"]["changed"], json!(["state", "runCount"]));
    let id = done("switched", "bypassPermissions");
    let mut later = testing::get(&db, &id);
    later.body_mut().set_trigger(&ScheduleTrigger::Cron("0 9 * * *".into()));
    later.body_mut().max_runs = Some(1);
    testing::put(&db, later);
    let over = update(&state, &id, json!({"enabled": true})).await.expect("changed");
    assert_eq!(
        (&over["state"], &over["approval"]["changed"]),
        (&json!("needs_approval"), &json!(["state", "runCount"]))
    );

    let id = done("safe", "auto");
    assert_eq!(update(&state, &id, again.clone()).await.expect("changed")["state"], "active");
    let id = done("mine", "bypassPermissions");
    let patch = serde_json::from_value(again).expect("a patch");
    let mine = crate::schedule::api::update(&state, &person, &id, patch, None).await.expect("changed");
    assert_eq!(mine.state, ScheduleStatus::Active, "a person starts it over");
}

/// What a person wrote as `reportTo` before is no reason to refuse a session's
/// change of something else, and it cannot put other words there.
#[tokio::test]
async fn a_report_to_that_was_there_is_left_alone() {
    let (_dir, state, _cfg, cwd) = with_boss();
    let person = approval::Writer::Person("user:ada".into());
    let body = json!({"trigger": {"cron": "0 9 * * *"}, "action": {"kind": "start_session", "source": "claude", "cwd": cwd, "prompt": "go", "reportTo": "whoever is there"}});
    let (made, _) = crate::schedule::api::create(&state, &person, serde_json::from_value(body).expect("a body"), None)
        .await
        .expect("created");
    let changed = update(&state, &made.id, json!({"action": {"title": "t"}})).await.expect("changed");
    assert_eq!(
        (&changed["action"]["title"], &changed["action"]["reportTo"]),
        (&json!("t"), &json!("whoever is there"))
    );
    let error = update(&state, &made.id, json!({"action": {"reportTo": "whoever else"}})).await;
    refused(&error.expect_err("refused"), 400, "session ref");
    let gone = update(&state, &made.id, json!({"action": {"reportTo": null}})).await.expect("changed");
    assert_eq!(gone["action"].get("reportTo"), None, "{gone}");
}

#[tokio::test]
async fn the_list_is_filtered_and_paged() {
    let (_dir, state, _cfg, cwd) = with_boss();
    for (name, report_to) in [("a", "self"), ("b", "codex/other"), ("c", "self")] {
        create(
            &state,
            json!({"name": name, "trigger": {"cron": "0 9 * * *"}, "action": {"cwd": cwd, "prompt": "go", "reportTo": report_to}}),
        )
        .await
        .expect("created");
    }
    let db = schedules::db(&state.paths);
    testing::put(
        &db,
        testing::schedule(
            "mine",
            ScheduleTrigger::Cron("0 9 * * *".into()),
            testing::start("/elsewhere", "go"),
            ScheduleStatus::Paused,
        ),
    );
    let mut newer = testing::get(&db, "mine").row;
    newer.id = "newer".into();
    newer.payload = newer.payload.replacen('{', r#"{"onlyOnPower":true,"#, 1);
    db.schedules(|s| s.put(&newer)).expect("a newer version's");
    let names = |listed: Value| -> Vec<String> {
        let schedules = listed["schedules"].as_array().expect("a list");
        schedules
            .iter()
            .map(|schedule| schedule["name"].as_str().expect("a name").to_string())
            .collect()
    };
    for (query, expected) in [
        (json!({}), vec!["a", "b", "c", "schedule mine"]),
        (json!({"reportTo": "self"}), vec!["a", "c"]),
        (json!({"createdBy": "self"}), vec!["a", "b", "c"]),
        (json!({"reportTo": " self "}), vec!["a", "c"]),
        (json!({"reportTo": " codex/other "}), vec!["b"]),
        (json!({"state": "paused"}), vec!["schedule mine"]),
        (json!({"cwd": "/elsewhere"}), vec!["schedule mine"]),
        (json!({"cwd": "/else"}), vec![]),
        (json!({"offset": 1, "limit": 2}), vec!["b", "c"]),
    ] {
        let listed = list(&state, query.clone()).await.expect("listed");
        assert_eq!(listed["unsupported"][0]["id"], "newer", "{query}: never left out without a word");
        assert_eq!(names(listed), expected, "{query}");
    }
    assert_eq!(list(&state, json!({"limit": 1})).await.expect("listed")["total"], 4, "of all pages");
    let one = list(&state, json!({"id": "newer"})).await.expect("listed");
    assert_eq!((one["total"].as_u64(), one["unsupported"].as_array().map(Vec::len)), (Some(0), Some(1)));
}

/// The switch is asked at every request, so it holds for a session that was
/// there before it was turned; what is stored goes on running.
#[tokio::test]
async fn the_switch_takes_away_the_changes_or_all_of_it() {
    let (_dir, state, _cfg, cwd) = with_boss();
    let body = json!({"trigger": {"cron": "0 9 * * *"}, "action": {"cwd": cwd, "prompt": "go"}});
    let id = id_of(&create(&state, body.clone()).await.expect("created"));
    let set = |schedules| {
        let limits = state.drive.agents.limits();
        state.drive.agents.set_limits(crate::agents::AgentsLimits { schedules, ..limits });
    };
    for (access, reads) in [(AgentSchedules::Read, true), (AgentSchedules::Off, false)] {
        set(access);
        let words = access.as_str();
        refused(&create(&state, body.clone()).await.expect_err("create"), 403, words);
        refused(&update(&state, &id, json!({"name": "n"})).await.expect_err("update"), 403, words);
        refused(&run(&state, &id).await.expect_err("run"), 403, words);
        let deleted = delete_agent_schedule(State(state.clone()), caller_of("boss"), ApiPath(id.clone())).await;
        refused(&deleted.expect_err("delete"), 403, words);
        assert_eq!(list(&state, json!({})).await.is_ok(), reads, "{words}");
        let runs = list_agent_schedule_runs(
            State(state.clone()),
            caller_of("boss"),
            ApiPath(id.clone()),
            ApiQuery(ScheduleRunsQuery::default()),
        );
        assert_eq!(runs.await.is_ok(), reads, "{words}");
    }
    let db = schedules::db(&state.paths);
    let tomorrow = std::time::SystemTime::now() + Duration::from_secs(25 * 3600);
    assert!(runner::claim_due(&db, tomorrow).is_ok_and(|claims| claims.len() <= 1));
    assert_eq!(testing::get(&db, &id).status(), Some(ScheduleStatus::Active));
    set(AgentSchedules::Manage);
    update(&state, &id, json!({"name": "n"})).await.expect("changed");

    let stranger = list_agent_schedules(State(state.clone()), caller_of("nobody"), ApiQuery(Default::default())).await;
    assert_eq!(stranger.expect_err("not on the bus").status().as_u16(), 403);
}

/// A change made from an action that somebody replaced meanwhile is refused:
/// it would put back what they took out.
#[tokio::test]
async fn a_change_made_from_an_older_action_is_refused() {
    let (_dir, state, _cfg, cwd) = with_boss();
    let made = create(&state, json!({"trigger": {"cron": "0 9 * * *"}, "action": {"cwd": cwd, "prompt": "go"}}))
        .await
        .expect("created");
    let id = id_of(&made);
    let db = schedules::db(&state.paths);
    let read = testing::get(&db, &id).body.expect("a body").action;
    update(&state, &id, json!({"action": {"prompt": "theirs"}})).await.expect("changed");
    let writer = approval::Writer::Agent("claude/boss".into());
    let patch = || serde_json::from_value(json!({"action": made["action"]})).expect("a patch");
    let error = crate::schedule::api::update(&state, &writer, &id, patch(), Some(&read))
        .await
        .expect_err("refused");
    refused(&error, 409, "at the same moment");
    let read = testing::get(&db, &id).body.expect("a body").action;
    assert_eq!(read["prompt"], "theirs");
    crate::schedule::api::update(&state, &writer, &id, patch(), Some(&read))
        .await
        .expect("made from what is there");
}

/// A session's runs by hand are all among the hour's scheduled starts, those
/// of the older routes' tasks too, which a person may run without end.
#[tokio::test]
async fn a_sessions_runs_by_hand_are_counted() {
    let (_dir, state, _cfg, cwd) = with_boss();
    let limits = state.drive.agents.limits();
    state.drive.agents.set_limits(crate::agents::AgentsLimits {
        max_scheduled_starts_per_hour: Some(2),
        max_scheduled_messages_per_hour: None,
        ..limits
    });
    let db = schedules::db(&state.paths);
    let mut task = testing::task("old", "0 9 * * *", &cwd);
    task.body_mut().overlap = Some(crate::schedule::model::ScheduleOverlap::Allow);
    testing::put(&db, task);
    for n in 1..=2 {
        assert_eq!(run(&state, "old").await.expect("ran")["status"], "started", "run {n}");
    }
    refused(&run(&state, "old").await.expect_err("refused"), 429, "2/hour");
    let person = approval::Writer::Person("user:ada".into());
    let ran = crate::schedule::api::run(&state, &person, "old").await.expect("a person's run");
    assert_eq!(ran.status, crate::schedule::model::ScheduleRunStatus::Started);
}
