//! What a session can do with schedules, and what it cannot.

use super::super::schedules::FIELDS;
use super::*;

use droppen_http::extract::deserialize_json;
use serde_json::json;

use crate::schedule::model::{ScheduleApprovedRun, ScheduleRunsQuery, ScheduleStatus, ScheduleTrigger};
use crate::schedule::{approval, store as schedules, testing, ScheduleState};

/// The harness with the session `boss` on it, and a directory to work in.
fn with_boss() -> (tempfile::TempDir, ScheduleState, Arc<Mutex<HarnessConfig>>, String) {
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

fn object(value: Value) -> ApiJson<Map<String, Value>> {
    let Value::Object(fields) = value else { panic!("an object") };
    ApiJson(fields)
}

/// What `boss` gets for creating `body`, as it is sent.
async fn create(state: &ScheduleState, body: Value) -> Result<Value, ApiError> {
    let made = create_agent_schedule(State(state.clone()), caller_of("boss"), object(body)).await?;
    Ok(serde_json::to_value(made.0).expect("json"))
}

/// What `boss` gets for changing the schedule `id`.
async fn update(state: &ScheduleState, id: &str, body: Value) -> Result<Value, ApiError> {
    let changed = update_agent_schedule(State(state.clone()), caller_of("boss"), ApiPath(id.to_string()), object(body)).await?;
    Ok(serde_json::to_value(changed.0).expect("json"))
}

async fn run(state: &ScheduleState, id: &str) -> Result<Value, ApiError> {
    let run = run_agent_schedule(State(state.clone()), caller_of("boss"), ApiPath(id.to_string())).await?;
    Ok(serde_json::to_value(run.0).expect("json"))
}

async fn list(state: &ScheduleState, query: Value) -> Result<Value, ApiError> {
    let query = serde_json::from_value(query).expect("a query");
    let listed = list_agent_schedules(State(state.clone()), caller_of("boss"), ApiQuery(query)).await?;
    Ok(serde_json::to_value(listed.0).expect("json"))
}

fn id_of(schedule: &Value) -> String {
    schedule["id"].as_str().expect("an id").to_string()
}

fn refused(error: &ApiError, status: u16, words: &str) {
    let said = error.body()["error"].as_str().unwrap_or_default().to_string();
    assert!(error.status().as_u16() == status && said.contains(words), "{} {said}", error.status());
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
    let safe = update(&state, &id, json!({"action": {"permission": "auto"}})).await.expect("changed");
    assert_eq!((&safe["state"], &safe["approval"]), (&json!("active"), &Value::Null));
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

    let made = create(&state, body(json!({}))).await.expect("created");
    let id = id_of(&made);
    for (change, words) in [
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
    refused(&error, 400, "its trigger `cron` or `at`; its action source, cwd, prompt,");
    assert!(!error.body().to_string().contains("tme-zone"), "{}", error.body());
    for field in FIELDS {
        let patch = json!({ field: null }).to_string();
        deserialize_json::<crate::schedule::model::ScheduleUpdate>(patch.as_bytes()).expect(field);
    }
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

/// A session that is not on the bus gets nothing.
#[tokio::test]
async fn a_stranger_is_refused() {
    let (_dir, state, _cfg, _cwd) = with_boss();
    let stranger = list_agent_schedules(State(state), caller_of("nobody"), ApiQuery(Default::default())).await;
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
