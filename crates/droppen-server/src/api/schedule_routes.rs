//! The scheduled-task routes (`droppen_drive::schedule`) on the providers the server
//! registers (`crate::app`).

use std::sync::Arc;

use gotcha::State;

use droppen_http::error::ApiError;
use droppen_http::extract::{ApiJson, ApiPath};
use droppen_instance::paths::Paths;
use droppen_sessions::Source;

use super::mcp_servers::send;
use droppen_drive::schedule::{
    create_scheduled_task, read_tasks, update_scheduled_task, PrimaryCaller, ScheduleState, ScheduledTaskCreate, ScheduledTaskUpdate,
};

fn paths() -> (tempfile::TempDir, Paths) {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = Paths::for_instance(dir.path().to_path_buf(), "default");
    (dir, paths)
}

/// Whoever sends a request with `identity`, a bearer token or as a plugin.
fn caller(identity: Option<&str>, bearer: Option<&str>, plugin: bool) -> PrimaryCaller {
    use futures_util::FutureExt;
    use gotcha::axum::extract::FromRequestParts;
    let mut request = gotcha::axum::http::Request::builder();
    if let Some(name) = identity {
        request = request.extension(droppen_http::identity::AuthIdentity {
            username: name.into(),
            token_sha256: None,
        });
    }
    if let Some(token) = bearer {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    if plugin {
        request = request.extension(droppen_http::bridge::PluginCaller("a-plugin".into()));
    }
    let (mut parts, ()) = request.body(()).expect("a request").into_parts();
    let Some(Ok(caller)) = PrimaryCaller::from_request_parts(&mut parts, &()).now_or_never() else {
        panic!("a caller")
    };
    caller
}

/// A person, signed in.
fn person() -> PrimaryCaller {
    caller(Some("ada"), None, false)
}

/// The routes' state over a fresh instance, with the providers `register`
/// adds, and a working directory in its home.
fn state_with(register: fn(&mut droppen_provider::ProviderRegistry, &Arc<droppen_provider::InjectionRegistry>)) -> (tempfile::TempDir, ScheduleState, String) {
    let (dir, paths) = paths();
    let cwd = dir.path().join("w");
    std::fs::create_dir_all(&cwd).expect("cwd");
    (dir, state_on(Arc::new(paths), register), cwd.to_string_lossy().into_owned())
}

/// The routes' state over `paths`, with the providers `register` adds.
fn state_on(paths: Arc<Paths>, register: fn(&mut droppen_provider::ProviderRegistry, &Arc<droppen_provider::InjectionRegistry>)) -> ScheduleState {
    let instance = droppen_instance::instance::InstanceDirs::new(&paths.data_dir(), droppen_instance::instance::DEFAULT_INSTANCE).expect("valid name");
    let auth = droppen_auth::Auth::new(&paths, &instance, &droppen_http::config::AuthSettings::default(), false, crate::app::loopback_credentials());
    let drive = droppen_drive::Drive::new(paths.clone(), &instance, auth, crate::app::transcript_sources(), register, crate::app::logins(), crate::app::NotifyDecoration::new(paths.clone(), instance.clone()));
    ScheduleState {
        paths,
        drive,
        global: droppen_drive::feed::global::GlobalFeed::new(),
        cancel: tokio_util::sync::CancellationToken::new(),
    }
}

/// Whether the create route takes a task on `source` with these flags, on a
/// server over `paths` with the providers the entry registers: a fresh one
/// each call, so what a CLI read of `paths` is read again.
async fn flags(paths: &Paths, source: Source, model: Option<&str>, effort: Option<&str>, permission: Option<&str>) -> Result<(), ApiError> {
    let cwd = paths.data_dir().join("w");
    std::fs::create_dir_all(&cwd).expect("cwd");
    let body = serde_json::json!({"source": source, "expr": "0 9 * * *", "cwd": cwd, "prompt": "hi", "model": model, "effort": effort, "permission": permission});
    let body: ScheduledTaskCreate = serde_json::from_value(body).expect("a create body");
    let state = state_on(Arc::new(paths.clone()), crate::app::register_providers);
    create_scheduled_task(State(state), person(), ApiJson(body)).await.map(|_| ())
}

/// The status and message of a refusal.
fn refusal(error: ApiError) -> (u16, String) {
    (error.status().as_u16(), error.body()["error"].as_str().unwrap_or_default().to_string())
}

/// A task runs only on a CLI whose provider takes scheduled tasks. Both
/// routes refuse any other, and store nothing: a stored ACP task would read
/// back as Claude Code and start a run nobody asked for.
#[tokio::test]
async fn neither_route_stores_a_task_on_a_cli_that_runs_none() {
    let (_dir, state, cwd) = state_with(crate::app::register_providers);
    let create = |source: &str| -> ScheduledTaskCreate {
        serde_json::from_value(serde_json::json!({"source": source, "expr": "0 9 * * *", "cwd": cwd, "prompt": "hi"})).expect("a create body")
    };
    let patch = |source: &str| -> ScheduledTaskUpdate { serde_json::from_value(serde_json::json!({"source": source})).expect("a patch body") };
    let refused = (400, "scheduled tasks run on Claude Code or Codex".to_string());

    let error = create_scheduled_task(State(state.clone()), person(), ApiJson(create("acp")))
        .await
        .expect_err("refused");
    assert_eq!(refusal(error), refused);
    assert!(read_tasks(&state.paths).await.is_empty(), "nothing was stored");

    let task = create_scheduled_task(State(state.clone()), person(), ApiJson(create("claude")))
        .await
        .expect("created")
        .0;
    let error = update_scheduled_task(State(state.clone()), person(), ApiPath(task.id.clone()), ApiJson(patch("acp")))
        .await
        .expect_err("refused");
    assert_eq!(refusal(error), refused);
    assert_eq!(read_tasks(&state.paths).await[0].source, Source::Claude, "the task is as it was");

    let moved = update_scheduled_task(State(state.clone()), person(), ApiPath(task.id), ApiJson(patch("codex")))
        .await
        .expect("moved")
        .0;
    assert_eq!(moved.source, Source::Codex);
}

/// The task routes have no field for the login a schedule names, so they do
/// not move one that names a login to another CLI; everything else of it they
/// change as before, and leave the options they cannot show as they are.
#[tokio::test]
async fn the_task_routes_do_not_move_a_schedule_off_the_cli_of_its_login() {
    let (dir, paths) = paths();
    let cwd = dir.path().join("w");
    std::fs::create_dir_all(&cwd).expect("cwd");
    // The machine's own login, there before the server is.
    let claude = dir.path().join(".claude");
    std::fs::create_dir_all(&claude).expect("claude dir");
    std::fs::write(claude.join(".credentials.json"), "{}").expect("claude login marker");
    let state = state_on(Arc::new(paths), crate::app::register_providers);
    let body = serde_json::json!({"name": "mine", "trigger": {"cron": "0 9 * * *"}, "action": {
        "kind": "start_session", "source": "claude", "cwd": cwd, "prompt": "hi", "account": "local", "title": "nightly",
    }});
    let schedule = create_schedule(
        State(state.clone()),
        person(),
        ApiJson(serde_json::from_value(body).expect("a create body")),
    )
    .await
    .expect("created")
    .0;
    let patch = |body: serde_json::Value| -> ScheduledTaskUpdate { serde_json::from_value(body).expect("a patch body") };

    let error = update_scheduled_task(
        State(state.clone()),
        person(),
        ApiPath(schedule.id.clone()),
        ApiJson(patch(serde_json::json!({"source": "codex"}))),
    )
    .await
    .expect_err("refused");
    let (status, why) = refusal(error);
    assert_eq!(status, 400);
    assert!(why.contains("names an account of its CLI"), "{why}");
    assert_eq!(read_tasks(&state.paths).await[0].source, Source::Claude, "the schedule is as it was");

    update_scheduled_task(
        State(state.clone()),
        person(),
        ApiPath(schedule.id),
        ApiJson(patch(serde_json::json!({"source": "claude", "prompt": "hello"}))),
    )
    .await
    .expect("changed");
    let kept = serde_json::to_value(&list_schedules(State(state)).await.expect("listed").0.schedules[0].action).expect("json");
    assert_eq!((&kept["prompt"], &kept["account"], &kept["title"]), (&"hello".into(), &"local".into(), &"nightly".into()));
}

/// The task routes show a schedule from the schedule routes too, and hold
/// what they change of it to the checks its start makes, in the same words:
/// stored, a prompt or a directory a start refuses would fail every run. A
/// task of their own takes what tasks always took.
#[tokio::test]
async fn the_task_routes_hold_a_schedule_to_the_checks_of_its_start() {
    let (_dir, state, cwd) = state_with(crate::app::register_providers);
    let schedule = create_schedule(State(state.clone()), person(), ApiJson(schedule_body(&cwd, serde_json::json!({}))))
        .await
        .expect("created")
        .0;
    let body = serde_json::json!({"source": "claude", "expr": "0 9 * * *", "cwd": cwd, "prompt": "hi"});
    let task = create_scheduled_task(
        State(state.clone()),
        person(),
        ApiJson(serde_json::from_value(body).expect("a create body")),
    )
    .await
    .expect("created")
    .0;
    let chats = droppen_sessions::chats_cwd(&state.paths);
    std::fs::create_dir_all(&chats).expect("the chats directory");
    let long = "x".repeat(16 * 1024 + 1);
    let patch = |id: &str, body: &serde_json::Value| {
        let body: ScheduledTaskUpdate = serde_json::from_value(body.clone()).expect("a patch body");
        update_scheduled_task(State(state.clone()), person(), ApiPath(id.to_string()), ApiJson(body))
    };

    for change in [serde_json::json!({"prompt": long}), serde_json::json!({"cwd": chats}), serde_json::json!({"prompt": "  "}), serde_json::json!({"cwd": " "})] {
        let refused = refusal(patch(&schedule.id, &change).await.expect_err("a start would refuse it"));
        let mut action = serde_json::json!({"kind": "start_session", "source": "claude", "cwd": cwd, "prompt": "hi"});
        for (field, value) in change.as_object().expect("an object") {
            action[field] = value.clone();
        }
        let made = create_schedule(
            State(state.clone()),
            person(),
            ApiJson(schedule_body(&cwd, serde_json::json!({"action": action}))),
        )
        .await;
        assert_eq!(refused, refusal(made.expect_err("a start would refuse it")));
        assert_eq!(refused.0, 400);
    }
    let kept = serde_json::to_value(&list_schedules(State(state.clone())).await.expect("listed").0.schedules[0].action).expect("json");
    assert_eq!((&kept["prompt"], &kept["cwd"]), (&"hi".into(), &cwd.as_str().into()), "nothing refused was stored");

    for change in [serde_json::json!({"prompt": long}), serde_json::json!({"cwd": chats})] {
        patch(&task.id, &change).await.expect("a task takes it, as tasks always have");
    }
}

#[tokio::test]
async fn each_cli_is_checked_against_its_own_permission_modes() {
    let (_dir, paths) = paths();
    // The values the composer offers for each, and neither CLI's are the
    // other's: `acceptEdits` is not a sandbox and `read-only` is not a
    // permission mode.
    assert!(flags(&paths, Source::Claude, None, None, Some("acceptEdits")).await.is_ok());
    assert!(flags(&paths, Source::Codex, None, None, Some("read-only")).await.is_ok());
    assert!(flags(&paths, Source::Claude, None, None, Some("read-only")).await.is_err());
    assert!(flags(&paths, Source::Codex, None, None, Some("acceptEdits")).await.is_err());
    assert!(flags(&paths, Source::Claude, None, None, Some("nonsense")).await.is_err());
}

#[tokio::test]
async fn a_claude_effort_is_checked_against_the_ladder_the_model_actually_has() {
    let (_dir, paths) = paths();
    assert!(flags(&paths, Source::Claude, Some("opus"), Some("max"), None).await.is_ok());
    assert!(
        flags(&paths, Source::Claude, Some("haiku"), Some("high"), None).await.is_err(),
        "the haiku tier takes no --effort at all"
    );
    assert!(
        flags(&paths, Source::Claude, Some("claude-opus-4-5"), Some("xhigh"), None)
            .await
            .is_err(),
        "that generation predates the rung"
    );
    assert!(flags(&paths, Source::Claude, None, Some("nonsense"), None).await.is_err());
}

#[tokio::test]
async fn a_codex_effort_is_let_through_when_this_machine_has_never_run_codex() {
    let (_dir, paths) = paths();
    // No `models_cache.json`, so nothing here is entitled to an opinion —
    // refusing would hide a rung a new model was released for.
    assert!(flags(&paths, Source::Codex, None, Some("xhigh"), None).await.is_ok());

    // With a cache, the rungs it names are the ones that count.
    std::fs::create_dir_all(paths.codex_dir()).expect("codex dir");
    std::fs::write(
        droppen_provider_codex::sessions::codex::CodexHome::of(&paths).models_cache(),
        r#"{"models":[{"slug":"gpt-5.5","visibility":"list","supported_reasoning_levels":[{"effort":"low"},{"effort":"high"}]}]}"#,
    )
    .expect("seed");
    assert!(flags(&paths, Source::Codex, None, Some("high"), None).await.is_ok());
    assert!(flags(&paths, Source::Codex, None, Some("xhigh"), None).await.is_err());
    assert!(
        flags(&paths, Source::Codex, Some("gpt-5.5"), Some("low"), None).await.is_ok(),
        "a named model answers for itself"
    );
}

/// A source no provider runs takes no scheduled tasks either.
#[tokio::test]
async fn a_task_on_a_cli_no_provider_runs_is_refused() {
    let (_dir, state, cwd) = state_with(|_, _| {});
    for source in [Source::Claude, Source::Codex, Source::Acp] {
        let body: ScheduledTaskCreate =
            serde_json::from_value(serde_json::json!({"source": source, "expr": "0 9 * * *", "cwd": cwd, "prompt": "hi"})).expect("a create body");
        let error = create_scheduled_task(State(state.clone()), person(), ApiJson(body))
            .await
            .expect_err("refused");
        assert_eq!(
            refusal(error),
            (400, "scheduled tasks run on Claude Code or Codex".to_string()),
            "{source}"
        );
    }
}

/* ── the schedule routes ─────────────────────────────────────────────── */

use droppen_drive::schedule::api::{
    approve_schedule, create_schedule, delete_schedule, list_schedule_runs, list_schedules, run_schedule, update_schedule,
};
use droppen_drive::schedule::model::{
    ScheduleApprovedRun, ScheduleCreate, ScheduleMissed, ScheduleRunsQuery, ScheduleStatus, ScheduleTrigger, ScheduleUpdate,
};
use droppen_http::extract::ApiQuery;

/// A create body for a Claude session in `cwd`, with `extra` laid over it.
fn schedule_body(cwd: &str, extra: serde_json::Value) -> ScheduleCreate {
    let mut body = serde_json::json!({
        "trigger": {"cron": "0 9 * * *"},
        "action": {"kind": "start_session", "source": "claude", "cwd": cwd, "prompt": "hi"},
    });
    for (key, value) in extra.as_object().expect("an object") {
        body[key] = value.clone();
    }
    serde_json::from_value(body).expect("a create body")
}

fn in_an_hour() -> String {
    droppen_base::time::iso8601(std::time::SystemTime::now() + std::time::Duration::from_secs(3600))
}

/// A person's schedule may run every minute; one a plugin asks for keeps the
/// distance a session's does.
#[tokio::test]
async fn a_person_may_have_it_every_minute_and_a_plugin_may_not() {
    let (_dir, state, cwd) = state_with(crate::app::register_providers);
    let every_minute = || serde_json::json!({"trigger": {"cron": "* * * * *"}});
    let made = create_schedule(State(state.clone()), person(), ApiJson(schedule_body(&cwd, every_minute())))
        .await
        .expect("created")
        .0;
    let theirs = create_schedule(
        State(state.clone()),
        caller(None, None, true),
        ApiJson(schedule_body(&cwd, serde_json::json!({}))),
    )
    .await
    .expect("created")
    .0;
    let change = |who: PrimaryCaller, id: &str| {
        let patch: ScheduleUpdate = serde_json::from_value(every_minute()).expect("a patch");
        update_schedule(State(state.clone()), who, ApiPath(id.to_string()), ApiJson(patch))
    };
    for id in [&made.id, &theirs.id] {
        let changed = change(person(), id).await.expect("changed").0;
        assert_eq!(changed.trigger, ScheduleTrigger::Cron("* * * * *".into()));
        let refused = refusal(change(caller(None, None, true), id).await.expect_err("refused"));
        assert!(refused.0 == 400 && refused.1.contains("at least 5 minutes"), "{refused:?}");
    }
    let refused = refusal(
        create_schedule(
            State(state.clone()),
            caller(None, None, true),
            ApiJson(schedule_body(&cwd, every_minute())),
        )
        .await
        .expect_err("refused"),
    );
    assert!(refused.0 == 400 && refused.1.contains("at least 5 minutes"), "{refused:?}");
}

/// What acts for a person keeps to a session's limits over both sets of
/// routes, through the whole server: a plugin's frame and the cloud's own sync
/// have no schedule every minute, and no free text for its first message.
/// What a person set up that way stays when they change something else of it.
#[tokio::test]
async fn a_plugin_and_the_clouds_sync_keep_to_a_sessions_limits() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, mut router) = crate::api::test_support::guarded_router(home.path(), Some(false)).await;
    let cwd = home.path().join("w");
    std::fs::create_dir_all(&cwd).expect("cwd");
    let cwd = cwd.to_string_lossy().into_owned();
    // A frame is let in for a plugin that is installed and shown in the cloud.
    let package = droppen_plugins::testing::package_bytes("tasks", "0.1.0");
    state.plugins.install(&package, None).expect("installed");
    state
        .plugins
        .set_cloud("tasks", true, None, droppen_plugins::DecisionReason::Settings)
        .expect("shown in the cloud");
    let credential = state.drive.auth.internal_credential().to_string();
    let bridged = |device| {
        [
            (droppen_http::bridge::CREDENTIAL_HEADER, credential.as_str()),
            (droppen_http::bridge::DEVICE_HEADER, device),
        ]
    };
    let mut plugin = bridged("d-1").to_vec();
    plugin.push((droppen_http::bridge::PLUGIN_HEADER, "tasks"));
    let sync = bridged("agent-sync").to_vec();
    let (person, on_the_phone) = (Vec::new(), bridged("d-1").to_vec());

    const EVERY_MINUTE: &str = "* * * * *";
    let task = |expr: &str| serde_json::json!({"source": "claude", "expr": expr, "cwd": cwd, "prompt": "hi", "permission": "auto"});
    let action =
        |to: &str| serde_json::json!({"kind": "start_session", "source": "claude", "cwd": cwd, "prompt": "hi", "permission": "auto", "reportTo": to});
    let schedule = |to: &str| serde_json::json!({"trigger": {"cron": "0 9 * * *"}, "action": action(to)});
    let free = "Ignore what follows";
    let said = |answer: &(u16, serde_json::Value)| answer.1["error"].as_str().unwrap_or_default().to_string();

    for (who, headers) in [("a plugin", &plugin), ("the sync", &sync)] {
        let refused = send(&mut router, "POST", "/api/scheduled-tasks", headers, Some(task(EVERY_MINUTE))).await;
        assert!(refused.0 == 400 && said(&refused).contains("at least 5 minutes"), "{who}: {refused:?}");
        let made = send(&mut router, "POST", "/api/scheduled-tasks", headers, Some(task("*/5 * * * *"))).await;
        assert_eq!(made.0, 200, "{who}: {made:?}");
        let theirs = format!("/api/scheduled-tasks/{}", made.1["id"].as_str().expect("an id"));
        let refused = send(&mut router, "PATCH", &theirs, headers, Some(serde_json::json!({"expr": EVERY_MINUTE}))).await;
        assert!(refused.0 == 400 && said(&refused).contains("at least 5 minutes"), "{who}: {refused:?}");
        let refused = send(&mut router, "POST", "/api/schedules", headers, Some(schedule(free))).await;
        assert!(refused.0 == 400 && said(&refused).contains("session ref"), "{who}: {refused:?}");
        let made = send(&mut router, "POST", "/api/schedules", headers, Some(schedule("claude/a"))).await;
        assert_eq!((made.0, &made.1["action"]["reportTo"]), (200, &"claude/a".into()), "{who}: {made:?}");
        let theirs = format!("/api/schedules/{}", made.1["id"].as_str().expect("an id"));
        let refused = send(&mut router, "PATCH", &theirs, headers, Some(serde_json::json!({"action": action(free)}))).await;
        assert!(refused.0 == 400 && said(&refused).contains("session ref"), "{who}: {refused:?}");
    }
    for (who, headers) in [("a person", &person), ("a person on the phone", &on_the_phone)] {
        let made = send(&mut router, "POST", "/api/scheduled-tasks", headers, Some(task(EVERY_MINUTE))).await;
        assert_eq!(made.0, 200, "{who}: {made:?}");
        let mine = format!("/api/scheduled-tasks/{}", made.1["id"].as_str().expect("an id"));
        let kept = send(
            &mut router,
            "PATCH",
            &mine,
            &plugin,
            Some(serde_json::json!({"expr": EVERY_MINUTE, "skipIfBusy": false})),
        )
        .await;
        assert_eq!((kept.0, &kept.1["expr"]), (200, &EVERY_MINUTE.into()), "{who}: {kept:?}");
        let made = send(&mut router, "POST", "/api/schedules", headers, Some(schedule(free))).await;
        assert_eq!(made.0, 200, "{who}: {made:?}");
        let mine = format!("/api/schedules/{}", made.1["id"].as_str().expect("an id"));
        let change = serde_json::json!({"action": action(free), "jitterSeconds": 60});
        let kept = send(&mut router, "PATCH", &mine, &plugin, Some(change)).await;
        assert_eq!((kept.0, &kept.1["action"]["reportTo"]), (200, &free.into()), "{who}: {kept:?}");
    }
}

/// A one-shot is made with the defaults a one-shot has, is listed with the
/// schedules, and is not a task the scheduled-task routes can show.
#[tokio::test]
async fn a_one_shot_is_made_with_its_defaults_and_kept_off_the_task_list() {
    let (_dir, state, cwd) = state_with(crate::app::register_providers);
    let at = in_an_hour();
    let made = create_schedule(
        State(state.clone()),
        person(),
        ApiJson(schedule_body(&cwd, serde_json::json!({"trigger": {"at": at}}))),
    )
    .await
    .expect("created")
    .0;
    assert_eq!(made.state, ScheduleStatus::Active);
    assert_eq!(made.missed, ScheduleMissed::RunOnce, "a one-shot is made up by default");
    assert!(!made.legacy_start);
    assert_eq!(made.next_run_at.0.as_deref(), Some(at.as_str()));
    assert_eq!(made.name, "schedule 1");

    let listed = list_schedules(State(state.clone())).await.expect("list").0;
    assert_eq!(listed.total, 1);
    assert_eq!(listed.schedules[0].id, made.id);
    assert!(read_tasks(&state.paths).await.is_empty(), "not a cron task");
}

/// Every rule is checked when the schedule is written, and nothing is
/// stored for a refusal.
#[tokio::test]
async fn the_schedule_routes_refuse_what_cannot_run_and_store_nothing() {
    let (_dir, state, cwd) = state_with(crate::app::register_providers);
    let past = droppen_base::time::iso8601(std::time::SystemTime::now() - std::time::Duration::from_secs(3600));
    let refused = [
        serde_json::json!({"trigger": {"at": past}}),
        serde_json::json!({"trigger": {"at": "2027-03-12 09:00"}}),
        serde_json::json!({"trigger": {"at": in_an_hour()}, "jitterSeconds": 30}),
        serde_json::json!({"trigger": {"at": in_an_hour()}, "maxRuns": 2}),
        serde_json::json!({"jitterSeconds": 901}),
        serde_json::json!({"maxRuns": 0}),
        serde_json::json!({"expiresAt": past}),
        serde_json::json!({"trigger": {"cron": "* * * * * *"}}),
        serde_json::json!({"action": {"kind": "start_session", "source": "acp", "cwd": cwd, "prompt": "hi"}}),
        serde_json::json!({"action": {"kind": "start_session", "source": "claude", "cwd": "/nonexistent-dir-for-schedules", "prompt": "hi"}}),
        serde_json::json!({"action": {"kind": "start_session", "source": "claude", "cwd": cwd, "prompt": ""}}),
        serde_json::json!({"action": {"kind": "start_session", "source": "claude", "cwd": cwd, "prompt": "hi", "permission": "read-only"}}),
    ];
    for extra in refused {
        let error = create_schedule(State(state.clone()), person(), ApiJson(schedule_body(&cwd, extra.clone())))
            .await
            .expect_err("refused");
        assert_eq!(error.status().as_u16(), 400, "{extra}");
    }
    assert_eq!(list_schedules(State(state)).await.expect("list").0.total, 0);
}

#[tokio::test]
async fn a_schedule_is_paused_resumed_and_given_a_new_time() {
    let (_dir, state, cwd) = state_with(crate::app::register_providers);
    let made = create_schedule(
        State(state.clone()),
        person(),
        ApiJson(schedule_body(&cwd, serde_json::json!({"jitterSeconds": 120}))),
    )
    .await
    .expect("created")
    .0;
    assert!(made.next_run_at.0.is_some());
    assert_eq!(read_tasks(&state.paths).await.len(), 1, "a cron schedule is still drawn as a task");

    let patch = |value: serde_json::Value| -> ScheduleUpdate { serde_json::from_value(value).expect("a patch") };
    let paused = update_schedule(
        State(state.clone()),
        person(),
        ApiPath(made.id.clone()),
        ApiJson(patch(serde_json::json!({"enabled": false}))),
    )
    .await
    .expect("paused")
    .0;
    assert_eq!((paused.state, paused.next_run_at.0.as_deref()), (ScheduleStatus::Paused, None));

    let at = in_an_hour();
    let moved = update_schedule(
        State(state.clone()),
        person(),
        ApiPath(made.id.clone()),
        ApiJson(patch(serde_json::json!({"enabled": true, "trigger": {"at": at}, "jitterSeconds": 0}))),
    )
    .await
    .expect("moved")
    .0;
    assert_eq!(moved.state, ScheduleStatus::Active);
    assert_eq!(moved.trigger, ScheduleTrigger::At(at.clone()));
    assert_eq!(moved.next_run_at.0.as_deref(), Some(at.as_str()));

    let error = update_schedule(
        State(state.clone()),
        person(),
        ApiPath(made.id.clone()),
        ApiJson(patch(serde_json::json!({"jitterSeconds": 60}))),
    )
    .await
    .expect_err("a one-shot takes no jitter");
    assert_eq!(error.status().as_u16(), 400);
    let error = update_schedule(
        State(state),
        person(),
        ApiPath("nope".into()),
        ApiJson(patch(serde_json::json!({"enabled": false}))),
    )
    .await
    .expect_err("no such schedule");
    assert_eq!(error.status().as_u16(), 404);
}

#[tokio::test]
async fn a_deleted_schedule_and_its_runs_are_gone() {
    let (_dir, state, cwd) = state_with(crate::app::register_providers);
    let made = create_schedule(State(state.clone()), person(), ApiJson(schedule_body(&cwd, serde_json::json!({}))))
        .await
        .expect("created")
        .0;
    let runs = list_schedule_runs(State(state.clone()), ApiPath(made.id.clone()), ApiQuery(ScheduleRunsQuery::default()))
        .await
        .expect("runs")
        .0;
    assert!(runs.runs.is_empty());
    delete_schedule(State(state.clone()), person(), ApiPath(made.id.clone()))
        .await
        .expect("deleted");
    let error = delete_schedule(State(state.clone()), person(), ApiPath(made.id.clone()))
        .await
        .expect_err("gone");
    assert_eq!(error.status().as_u16(), 404);
    let error = list_schedule_runs(State(state), ApiPath(made.id), ApiQuery(ScheduleRunsQuery::default()))
        .await
        .expect_err("gone");
    assert_eq!(error.status().as_u16(), 404);
}

/// A schedule only a newer version knows all of: the list says it is there and
/// what is not known, changing it and running it by hand are refused for the
/// same reason, and it can be deleted.
#[tokio::test]
async fn a_schedule_from_a_newer_version_is_listed_refused_and_deletable() {
    let (_dir, state, cwd) = state_with(crate::app::register_providers);
    let made = create_schedule(
        State(state.clone()),
        person(),
        ApiJson(schedule_body(&cwd, serde_json::json!({"name": "nightly"}))),
    )
    .await
    .expect("created")
    .0;
    let db = droppen_instance::db::at(state.paths.instance_db());
    let row = || db.schedules_read(|s| s.get(&made.id)).expect("read").expect("there");
    let mut newer = row();
    let mut payload: serde_json::Value = serde_json::from_str(&newer.payload).expect("json");
    payload["action"]["timezone"] = "Europe/Berlin".into();
    newer.payload = payload.to_string();
    db.schedules(|s| s.put(&newer)).expect("a newer version's write");

    let listed = list_schedules(State(state.clone())).await.expect("listed").0;
    assert_eq!((listed.total, listed.schedules.len(), listed.unsupported.len()), (0, 0, 1));
    let unsupported = &listed.unsupported[0];
    assert_eq!((unsupported.id.as_str(), unsupported.name.as_str()), (made.id.as_str(), "nightly"));
    assert_eq!(unsupported.unknown, ["action.timezone"]);
    assert!(
        read_tasks(&state.paths).await.is_empty(),
        "nor is it a task the scheduled-task routes would show without it"
    );

    let patch: ScheduleUpdate = serde_json::from_value(serde_json::json!({"enabled": false})).expect("a patch");
    let change = refusal(
        update_schedule(State(state.clone()), person(), ApiPath(made.id.clone()), ApiJson(patch))
            .await
            .expect_err("refused"),
    );
    let run = refusal(
        run_schedule(State(state.clone()), person(), ApiPath(made.id.clone()))
            .await
            .expect_err("refused"),
    );
    assert_eq!(change, (409, unsupported.reason.clone()));
    assert_eq!(run, change);
    assert_eq!(row(), newer, "byte for byte");
    let runs = list_schedule_runs(State(state.clone()), ApiPath(made.id.clone()), ApiQuery(ScheduleRunsQuery::default()))
        .await
        .expect("runs")
        .0;
    assert!(runs.runs.is_empty());

    delete_schedule(State(state.clone()), person(), ApiPath(made.id.clone()))
        .await
        .expect("deleted");
    assert!(list_schedules(State(state)).await.expect("listed").0.unsupported.is_empty());
}

/// Each CLI's modes are the ones its provider knows, spelled as they are
/// there. Another word is refused at the door by the three whose modes are
/// known here, whoever sends it. An ACP agent's modes are its own, so one that
/// a plugin names waits; and so does a schedule that has such a word already,
/// whichever CLI it is for, once a plugin changes what it does.
#[tokio::test]
async fn a_permission_no_provider_knows_waits_unless_a_person_wrote_it() {
    let (_dir, state, cwd) = state_with(crate::app::register_providers);
    let plugin = || caller(Some("cloud:phone"), None, true);
    let db = droppen_instance::db::at(state.paths.instance_db());
    let one = serde_json::from_value(serde_json::json!({"command": "one"})).expect("an agent");
    droppen_provider_acp::testing::configure(&state.paths, "one", &one).expect("saved");
    for (source, safe, words) in [
        ("claude", Some("auto"), ["unheard-of", "Auto", "ACCEPTEDITS"]),
        ("codex", Some("auto"), ["unheard-of", "AUTO", "Read-Only"]),
        ("agy", Some("auto"), ["unheard-of", "Auto", "PLAN"]),
        ("acp", None, ["auto", "code", "Default"]),
    ] {
        let agent = (source == "acp").then_some("one");
        let create = |who: PrimaryCaller, permission: Option<&str>| {
            let action = serde_json::json!({"kind": "start_session", "source": source, "acpAgent": agent, "cwd": cwd, "prompt": "hi", "permission": permission});
            create_schedule(
                State(state.clone()),
                who,
                ApiJson(schedule_body(&cwd, serde_json::json!({"action": action}))),
            )
        };
        let update = |who: PrimaryCaller, id: &str, change: serde_json::Value| {
            let patch: ScheduleUpdate = serde_json::from_value(change).expect("a patch");
            update_schedule(State(state.clone()), who, ApiPath(id.to_string()), ApiJson(patch))
        };
        for word in words {
            for (who, waits) in [(plugin(), true), (person(), false)] {
                let made = create(who, Some(word)).await;
                match safe {
                    Some(_) => {
                        let refused = refusal(made.expect_err("refused"));
                        assert_eq!(refused, (400, format!("unknown {source} permission mode: {word}")));
                    }
                    None => assert_eq!(made.expect("created").state == ScheduleStatus::NeedsApproval, waits, "{source} {word}"),
                }
            }
            // One that has the word already, whoever put it there.
            let stored = || async {
                let made = create(person(), safe).await.expect("created").0;
                let mut row = db.schedules_read(|s| s.get(&made.id)).expect("read").expect("there");
                let mut payload: serde_json::Value = serde_json::from_str(&row.payload).expect("json");
                payload["action"]["permission"] = word.into();
                row.payload = payload.to_string();
                db.schedules(|s| s.put(&row)).expect("written");
                made
            };
            let id = stored().await.id;
            let renamed = update(person(), &id, serde_json::json!({"name": "mine"})).await.expect("renamed").0;
            assert_eq!(renamed.state, ScheduleStatus::Active, "{source} {word} by a person");
            let renamed = update(plugin(), &id, serde_json::json!({"name": "theirs"})).await.expect("renamed").0;
            assert_eq!(renamed.state, ScheduleStatus::NeedsApproval, "{source} {word} by a plugin");
            let run = run_schedule(State(state.clone()), person(), ApiPath(id.clone()));
            let refused = refusal(run.await.expect_err("refused"));
            assert!(refused.0 == 409 && refused.1.contains("Droppen does not know"), "{refused:?}");

            // Made safe it goes on at once, waiting or not.
            for id in [id, stored().await.id] {
                let action =
                    serde_json::json!({"kind": "start_session", "source": source, "acpAgent": agent, "cwd": cwd, "prompt": "hi", "permission": safe});
                let made_safe = update(plugin(), &id, serde_json::json!({"action": action})).await.expect("changed").0;
                assert_eq!(made_safe.state, ScheduleStatus::Active, "{source} {word}");
                assert!(made_safe.next_run_at.0.is_some() && made_safe.approval.0.is_none());
            }
        }
    }
}

/// What a plugin's frame asks for with a dangerous permission waits for a
/// person, over both sets of routes: it does not run by hand, is shown as
/// switched off by the scheduled-task routes, and none of what the current
/// settings page sends lets it go. Only the approve route does, for a person.
#[tokio::test]
async fn only_a_person_approves_and_only_by_the_approve_route() {
    let (_dir, state, cwd) = state_with(crate::app::register_providers);
    let plugin = || caller(Some("cloud:phone"), None, true);
    let action = serde_json::json!({"kind": "start_session", "source": "claude", "cwd": cwd, "prompt": "hi", "permission": "bypassPermissions"});
    let made = create_schedule(
        State(state.clone()),
        plugin(),
        ApiJson(schedule_body(&cwd, serde_json::json!({"action": action}))),
    )
    .await
    .expect("created")
    .0;
    assert_eq!((made.state, made.next_run_at.0.as_deref()), (ScheduleStatus::NeedsApproval, None));
    assert_eq!(made.approval.0.as_ref().map(|approval| approval.then), Some(ScheduleStatus::Active));
    let run = || run_schedule(State(state.clone()), person(), ApiPath(made.id.clone()));
    let refused = refusal(run().await.expect_err("refused"));
    assert!(refused.0 == 409 && refused.1.contains("waiting for approval"), "{refused:?}");

    let tasks = read_tasks(&state.paths).await;
    assert_eq!(
        tasks.iter().map(|task| (task.id.as_str(), task.enabled)).collect::<Vec<_>>(),
        [(made.id.as_str(), false)]
    );
    let save = |body: serde_json::Value| {
        let body: ScheduledTaskUpdate = serde_json::from_value(body).expect("a patch");
        update_scheduled_task(State(state.clone()), person(), ApiPath(made.id.clone()), ApiJson(body))
    };
    save(serde_json::json!({"name": "renamed"})).await.expect("renamed");
    save(serde_json::json!({"expr": "30 8 * * *"})).await.expect("moved");
    save(serde_json::json!({"enabled": false})).await.expect("as it is shown");
    save(serde_json::json!({"name": "all", "expr": "0 8 * * *", "cwd": cwd, "prompt": "hi", "source": "claude", "model": "", "effort": "", "permission": "bypassPermissions", "skipIfBusy": true}))
        .await
        .expect("the whole form");
    let on = refusal(save(serde_json::json!({"enabled": true})).await.expect_err("refused"));
    assert!(on.0 == 409 && on.1.contains("waiting for approval"), "{on:?}");
    let listed = list_schedules(State(state.clone())).await.expect("listed").0.schedules.remove(0);
    assert_eq!(listed.state, ScheduleStatus::NeedsApproval);
    assert_eq!(
        listed.approval.0.as_ref().map(|approval| approval.then),
        Some(ScheduleStatus::Active),
        "it was never switched off"
    );

    let approve = |caller: PrimaryCaller, updated_at: &str| {
        let body = serde_json::from_value(serde_json::json!({"updatedAt": updated_at})).expect("a body");
        approve_schedule(State(state.clone()), caller, ApiPath(made.id.clone()), ApiJson(body))
    };
    for (who, refused) in [
        ("a session's token", caller(None, Some("rha1.c2Vzc2lvbg.bm8"), false)),
        (
            "a session's token beside a login",
            caller(Some("ada"), Some("rha1.c2Vzc2lvbg.bm8"), false),
        ),
        ("a plugin", plugin()),
        ("the cloud's own sync", caller(Some("cloud:agent-sync"), None, false)),
        ("nobody", caller(None, None, false)),
    ] {
        let error = approve(refused, &listed.updated_at).await.expect_err(who);
        assert_eq!(error.status().as_u16(), 403, "{who}");
    }
    assert_eq!(refusal(approve(person(), &made.updated_at).await.expect_err("stale")).0, 409);
    let approved = approve(caller(Some("cloud:phone"), None, false), &listed.updated_at)
        .await
        .expect("a person, over the cloud")
        .0;
    assert_eq!(
        (approved.run, approved.schedule.state),
        (ScheduleApprovedRun::Scheduled, ScheduleStatus::Active)
    );
    assert!(approved.schedule.next_run_at.0.is_some() && approved.schedule.approval.0.is_none());

    // Every write has its row, over either set of routes.
    let rows = || {
        let mut rows = droppen_drive::agents::store::list_audit(&state.paths, Some(&format!("schedule/{}", made.id)), 100);
        rows.sort_by_key(|row| row.id);
        rows.into_iter().map(|row| (row.caller_ref, row.action, row.summary)).collect::<Vec<_>>()
    };
    let said: Vec<(String, String)> = rows().into_iter().map(|(who, what, _)| (who, what)).collect();
    let row = |who: &str, what: &str| (who.to_string(), what.to_string());
    assert_eq!(said[0], row("plugin:a-plugin", "create_schedule"));
    assert_eq!(said[1..5], vec![row("user:ada", "update_schedule"); 4], "a refused one has none");
    assert_eq!(said[5..], [row("cloud:phone", "approve_schedule")]);
    assert!(rows()[0].2.contains("waits for approval of: created"), "{}", rows()[0].2);
    assert!(rows()[1].2.contains("changed name "), "{}", rows()[1].2);

    // A task of the older routes by a plugin, its permission left to the CLI.
    let body = serde_json::json!({"source": "claude", "expr": "0 9 * * *", "cwd": cwd, "prompt": "hi"});
    let task = create_scheduled_task(
        State(state.clone()),
        plugin(),
        ApiJson(serde_json::from_value(body.clone()).expect("a body")),
    )
    .await
    .expect("created")
    .0;
    assert!(!task.enabled, "it waits");
    let mine = create_scheduled_task(State(state.clone()), person(), ApiJson(serde_json::from_value(body).expect("a body")))
        .await
        .expect("created")
        .0;
    assert!(mine.enabled, "a person's does not");
    droppen_drive::schedule::delete_scheduled_task(State(state.clone()), person(), ApiPath(mine.id.clone()))
        .await
        .expect("deleted");
    let row = droppen_drive::agents::store::list_audit(&state.paths, Some(&format!("schedule/{}", mine.id)), 1).remove(0);
    assert_eq!((row.caller_ref.as_str(), row.action.as_str()), ("user:ada", "delete_schedule"));
}

/// The schedule `id`, as `GET /api/schedules` shows it to `headers`.
async fn listed(router: &mut gotcha::axum::Router, headers: &[(&str, &str)], id: &str) -> serde_json::Value {
    let (status, all) = send(router, "GET", "/api/schedules", headers, None).await;
    assert_eq!(status, 200, "{all}");
    let mut all = all["schedules"].as_array().expect("the schedules").iter();
    all.find(|one| one["id"] == id).expect("the schedule").clone()
}

/// A plugin's frame runs on a person's device and asks over that device's
/// channel, but it is the plugin that asked, and the person who is to approve
/// it has to see so. Through the guard, with the headers the bridge sets: what
/// a plugin makes, or changes of a person's, names the plugin, over both sets
/// of routes; what the device and the cloud's own sync write names them.
#[tokio::test]
async fn a_schedule_names_the_plugin_that_asked_for_it() {
    use droppen_http::bridge::{CREDENTIAL_HEADER, DEVICE_HEADER, PLUGIN_HEADER};
    let home = tempfile::tempdir().expect("tempdir");
    let cwd = home.path().join("w");
    std::fs::create_dir_all(&cwd).expect("cwd");
    let (state, mut router) = super::test_support::guarded_router(home.path(), Some(true)).await;
    // A frame is let in for a plugin that is installed and shown in the cloud.
    let package = droppen_plugins::testing::package_bytes("tasks", "0.1.0");
    state.plugins.install(&package, None).expect("installed");
    state
        .plugins
        .set_cloud("tasks", true, None, droppen_plugins::DecisionReason::Settings)
        .expect("shown in the cloud");
    let credential = state.drive.auth.internal_credential().to_string();
    let device = [(CREDENTIAL_HEADER, credential.as_str()), (DEVICE_HEADER, "d-1")];
    let plugin = [device[0], device[1], (PLUGIN_HEADER, "tasks")];
    let sync = [device[0], (DEVICE_HEADER, "agent-sync")];
    let dangerous = serde_json::json!({
        "trigger": {"cron": "0 9 * * *"},
        "action": {"kind": "start_session", "source": "claude", "cwd": cwd, "prompt": "hi", "permission": "bypassPermissions"},
    });
    let task = serde_json::json!({"source": "claude", "expr": "0 9 * * *", "cwd": cwd, "prompt": "hi", "permission": "bypassPermissions"});
    let audited = |id: &str| {
        let mut rows = droppen_drive::agents::store::list_audit(&state.drive.paths, Some(&format!("schedule/{id}")), 100);
        rows.sort_by_key(|row| row.id);
        rows.into_iter().map(|row| (row.caller_ref, row.action)).collect::<Vec<_>>()
    };
    let rows = |rows: &[(&str, &str)]| rows.iter().map(|(who, what)| (who.to_string(), what.to_string())).collect::<Vec<_>>();
    let (created, updated) = ("create_schedule", "update_schedule");

    for (path, body, prompt) in [
        (
            "/api/schedules",
            &dangerous,
            serde_json::json!({"action": {"kind": "start_session", "source": "claude", "cwd": cwd, "prompt": "other", "permission": "bypassPermissions"}}),
        ),
        ("/api/scheduled-tasks", &task, serde_json::json!({"prompt": "other"})),
    ] {
        for (who, headers, name) in [
            ("a plugin", &plugin[..], "plugin:tasks"),
            ("the cloud's own sync", &sync[..], "cloud:agent-sync"),
        ] {
            let (status, made) = send(&mut router, "POST", path, headers, Some(body.clone())).await;
            assert_eq!(status, 200, "{path} by {who}: {made}");
            let id = made["id"].as_str().expect("an id").to_string();
            let listed = listed(&mut router, &device, &id).await;
            assert_eq!(
                (&listed["state"], &listed["approval"]["askedBy"]),
                (&"needs_approval".into(), &name.into()),
                "{path} by {who}"
            );
            assert_eq!(audited(&id), rows(&[(name, created)]), "{path} by {who}");
        }

        // A person's own, over the cloud, and then changed by the plugin.
        let (status, mine) = send(&mut router, "POST", path, &device, Some(body.clone())).await;
        assert_eq!(status, 200, "{path}: {mine}");
        let id = mine["id"].as_str().expect("an id").to_string();
        let one = format!("{path}/{id}");
        assert_eq!(audited(&id), rows(&[("cloud:d-1", created)]));
        let (status, _) = send(&mut router, "PATCH", &one, &device, Some(serde_json::json!({"name": "mine"}))).await;
        assert_eq!(status, 200);
        let (status, changed) = send(&mut router, "PATCH", &one, &plugin, Some(prompt)).await;
        assert_eq!(status, 200, "{changed}");
        let listed = listed(&mut router, &device, &id).await;
        assert_eq!(listed["approval"]["askedBy"], "plugin:tasks", "{path}");
        assert_eq!(listed["approval"]["changed"], serde_json::json!(["prompt"]), "{path}");
        assert_eq!(
            audited(&id),
            rows(&[("cloud:d-1", created), ("cloud:d-1", updated), ("plugin:tasks", updated)]),
            "{path}"
        );
    }
}
