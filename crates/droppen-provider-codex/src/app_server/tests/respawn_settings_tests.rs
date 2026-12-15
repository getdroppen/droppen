//! Fake-CLI and driver tests verifying that Codex sessions preserve `model`,
//! `effort`, and `sandboxPolicy` across between-turn MCP respawns and
//! crash-recovery restarts without mutating `thread/resume`.

use super::fake_codex::{codex, fake_codex_registry, fake_codex_registry_with_decoration};
use super::mcp_tests::ExtraCodexDecoration;
use super::*;

fn read_stdin_requests(work: &std::path::Path) -> Vec<Value> {
    std::fs::read_to_string(work.join("codex-stdin.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect()
}

fn spawn_count(work: &std::path::Path) -> usize {
    std::fs::read_to_string(work.join("codex-calls.txt"))
        .unwrap_or_default()
        .lines()
        .filter(|line| *line == "spawn")
        .count()
}

async fn wait_until_idle(runs: &CodexRuns, id: &str) {
    for _ in 0..300 {
        if runs
            .codex_handle(id)
            .is_some_and(|h| h.state().phase == Phase::Idle && h.state().queued == 0)
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("codex session {id} did not settle to idle");
}

async fn retire_if_live(runs: &CodexRuns, id: &str) {
    if let Some(handle) = runs.codex_handle(id).filter(Handle::alive) {
        wait_until_idle(runs, id).await;
        retire(&handle).await.expect("retire codex");
    }
}

/// Between-turn MCP refresh respawn must keep the session's active `model`,
/// `effort`, and `sandboxPolicy` when the queued message omits them, even when
/// `thread/resume` returns Codex's own default model.
#[tokio::test]
async fn codex_mcp_respawn_preserves_settings_for_modeless_turn() {
    let home = tempfile::tempdir().expect("tempdir");
    let work = home.path().join("work");
    std::fs::create_dir_all(&work).expect("work");
    std::fs::write(
        work.join("thread-settings.json"),
        r#"{"model":"default-m","reasoningEffort":"low","sandbox":{"type":"readOnly"}}"#,
    )
    .expect("thread settings");
    std::fs::write(work.join("sleep.txt"), "1.0").expect("sleep");

    let deco = ExtraCodexDecoration::new();
    let (_guard, registry) = fake_codex_registry_with_decoration(home.path(), "default", deco);
    let providers = codex_only(&registry);
    let runs = codex(&providers).clone();
    runs.set_retire_graces(Duration::from_millis(200), Duration::from_millis(200));

    let codex_provider = providers.provider::<Codex>().expect("Codex");
    let initial_options = SendOptions {
        model: Some("custom-m".into()),
        effort: Some("high".into()),
        permission: Some("auto".into()),
        ..SendOptions::default()
    };
    let id = codex_provider
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: work.to_str().unwrap(),
                text: "turn 1",
                options: &initial_options,
            },
        )
        .await
        .expect("start codex");
    for _ in 0..200 {
        if runs
            .codex_handle(&id)
            .is_some_and(|h| h.state().phase == Phase::Working && h.state().queued == 0)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(runs.codex_handle(&id).expect("live").state().phase, Phase::Working);

    // Queue a model-less message while turn 1 is in flight, then trigger MCP refresh.
    codex_provider
        .run()
        .send(
            providers.gate(),
            SendTo {
                id: &id,
                cwd: Some(work.to_str().unwrap()),
                text: "turn 2 without model",
                options: &SendOptions::default(),
            },
        )
        .await
        .expect("queue turn 2");
    let spawns_before = spawn_count(&work);
    providers.renew_extra_mcp(&[]).await;
    std::fs::remove_file(work.join("sleep.txt")).expect("remove sleep");

    for _ in 0..300 {
        if spawn_count(&work) == spawns_before + 1
            && runs
                .codex_handle(&id)
                .is_some_and(|h| h.state().phase == Phase::Idle && h.state().queued == 0)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(spawn_count(&work), spawns_before + 1, "codex must respawn for MCP refresh");

    let requests = read_stdin_requests(&work);
    let resumes: Vec<&Value> = requests.iter().filter(|r| r["method"] == "thread/resume").collect();
    assert_eq!(resumes.len(), 1, "one thread/resume expected: {resumes:?}");
    assert!(
        resumes[0]["params"].get("model").is_none(),
        "thread/resume must not send a model field: {}",
        resumes[0]
    );

    let turn_starts: Vec<&Value> = requests.iter().filter(|r| r["method"] == "turn/start").collect();
    assert_eq!(turn_starts.len(), 2, "two turn/start requests expected: {turn_starts:?}");
    assert_eq!(turn_starts[1]["params"]["model"], "custom-m", "turn 2 must keep custom-m: {}", turn_starts[1]);
    assert_eq!(turn_starts[1]["params"]["effort"], "high", "turn 2 must keep effort: {}", turn_starts[1]);
    assert_eq!(
        turn_starts[1]["params"]["sandboxPolicy"]["type"],
        "workspaceWrite",
        "turn 2 must keep sandboxPolicy: {}",
        turn_starts[1]
    );

    let settings = runs.codex_handle(&id).expect("live").shared.lock().unwrap().settings.clone();
    assert_eq!(settings["model"], "custom-m", "state.settings must not revert to default-m: {settings}");
    assert_eq!(settings["effort"], "high", "state.settings must keep effort: {settings}");
    assert_eq!(settings["sandboxPolicy"]["type"], "workspaceWrite", "{settings}");

    retire_if_live(&runs, &id).await;
}

/// When a message queued across an MCP refresh respawn explicitly switches to
/// a different model without naming an effort, `turn/start` must use the new
/// model and must NOT apply the previous model's `effort`.
#[tokio::test]
async fn codex_mcp_respawn_explicit_new_model_skips_previous_effort() {
    let home = tempfile::tempdir().expect("tempdir");
    let work = home.path().join("work");
    std::fs::create_dir_all(&work).expect("work");
    std::fs::write(
        work.join("thread-settings.json"),
        r#"{"model":"default-m","reasoningEffort":"low","sandbox":{"type":"readOnly"}}"#,
    )
    .expect("thread settings");
    std::fs::write(work.join("sleep.txt"), "1.0").expect("sleep");

    let deco = ExtraCodexDecoration::new();
    let (_guard, registry) = fake_codex_registry_with_decoration(home.path(), "default", deco);
    let providers = codex_only(&registry);
    let runs = codex(&providers).clone();
    runs.set_retire_graces(Duration::from_millis(200), Duration::from_millis(200));

    let codex_provider = providers.provider::<Codex>().expect("Codex");
    let initial_options = SendOptions {
        model: Some("custom-m".into()),
        effort: Some("high".into()),
        permission: Some("auto".into()),
        ..SendOptions::default()
    };
    let id = codex_provider
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: work.to_str().unwrap(),
                text: "turn 1",
                options: &initial_options,
            },
        )
        .await
        .expect("start codex");
    for _ in 0..200 {
        if runs
            .codex_handle(&id)
            .is_some_and(|h| h.state().phase == Phase::Working && h.state().queued == 0)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let switch_options = SendOptions {
        model: Some("other-m".into()),
        ..SendOptions::default()
    };
    codex_provider
        .run()
        .send(
            providers.gate(),
            SendTo {
                id: &id,
                cwd: Some(work.to_str().unwrap()),
                text: "turn 2 new model",
                options: &switch_options,
            },
        )
        .await
        .expect("queue turn 2");
    let spawns_before = spawn_count(&work);
    providers.renew_extra_mcp(&[]).await;
    std::fs::remove_file(work.join("sleep.txt")).expect("remove sleep");

    for _ in 0..300 {
        if spawn_count(&work) == spawns_before + 1
            && runs
                .codex_handle(&id)
                .is_some_and(|h| h.state().phase == Phase::Idle && h.state().queued == 0)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(spawn_count(&work), spawns_before + 1);

    let requests = read_stdin_requests(&work);
    let turn_starts: Vec<&Value> = requests.iter().filter(|r| r["method"] == "turn/start").collect();
    assert_eq!(turn_starts.len(), 2, "{turn_starts:?}");
    let turn2 = &turn_starts[1]["params"];
    assert_eq!(turn2["model"], "other-m", "explicit new model must win: {turn2}");
    assert!(
        turn2.get("effort").is_none(),
        "old effort must not be backfilled when switching models: {turn2}"
    );
    assert_eq!(turn2["sandboxPolicy"]["type"], "workspaceWrite", "{turn2}");

    let settings = runs.codex_handle(&id).expect("live").shared.lock().unwrap().settings.clone();
    assert_eq!(settings["model"], "other-m", "{settings}");
    assert!(settings["effort"].is_null(), "old effort must not linger on new model: {settings}");
    assert_eq!(settings["sandboxPolicy"]["type"], "workspaceWrite", "{settings}");

    retire_if_live(&runs, &id).await;
}

/// Crash recovery with a model-less message still sitting in the journal queue
/// must backfill the pre-crash model, effort, and sandboxPolicy on the
/// recovered `turn/start`.
#[tokio::test]
async fn codex_crash_recovery_preserves_settings_for_leftover_queued_message() {
    let home = tempfile::tempdir().expect("tempdir");
    let work = home.path().join("work");
    std::fs::create_dir_all(&work).expect("work");
    std::fs::write(
        work.join("thread-settings.json"),
        r#"{"model":"default-m","reasoningEffort":"low","sandbox":{"type":"readOnly"}}"#,
    )
    .expect("thread settings");
    std::fs::write(work.join("sleep.txt"), "30.0").expect("sleep");

    let (_guard, registry) = fake_codex_registry(home.path(), "codex-crash-settings");
    let providers = codex_only(&registry);
    let runs = codex(&providers).clone();
    let codex_provider = providers.provider::<Codex>().expect("Codex");

    let initial_options = SendOptions {
        model: Some("custom-m".into()),
        effort: Some("high".into()),
        permission: Some("auto".into()),
        ..SendOptions::default()
    };
    let id = codex_provider
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: work.to_str().unwrap(),
                text: "turn 1 before crash",
                options: &initial_options,
            },
        )
        .await
        .expect("start codex");
    for _ in 0..200 {
        if runs
            .codex_handle(&id)
            .is_some_and(|h| h.state().phase == Phase::Working && h.state().queued == 0)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Queue a model-less message behind turn 1, then kill the Codex process.
    codex_provider
        .run()
        .send(
            providers.gate(),
            SendTo {
                id: &id,
                cwd: Some(work.to_str().unwrap()),
                text: "queued before crash",
                options: &SendOptions::default(),
            },
        )
        .await
        .expect("queue before crash");
    for _ in 0..200 {
        if runs.codex_handle(&id).is_some_and(|h| h.state().queued == 1) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let pid = app_server_record(&registry.host.journal, &id)
        .expect("journal record before crash")
        .cli_pid;
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGKILL);
    }
    for _ in 0..300 {
        if runs.codex_handle(&id).is_some_and(|h| !h.alive()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        runs.codex_handle(&id).is_some_and(|h| !h.alive()),
        "driver must mark handle dead after SIGKILL"
    );

    // Recover by delivering another model-less message; the leftover queued
    // message submits first and must inherit the pre-crash model & settings.
    std::fs::remove_file(work.join("sleep.txt")).expect("remove sleep");
    codex_provider
        .run()
        .send(
            providers.gate(),
            SendTo {
                id: &id,
                cwd: Some(work.to_str().unwrap()),
                text: "after crash recovery",
                options: &SendOptions::default(),
            },
        )
        .await
        .expect("recover session");

    for _ in 0..300 {
        let starts = read_stdin_requests(&work)
            .into_iter()
            .filter(|r| r["method"] == "turn/start")
            .count();
        if starts >= 3
            && runs
                .codex_handle(&id)
                .is_some_and(|h| h.alive() && h.state().phase == Phase::Idle && h.state().queued == 0)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let requests = read_stdin_requests(&work);
    let turn_starts: Vec<&Value> = requests.iter().filter(|r| r["method"] == "turn/start").collect();
    assert_eq!(turn_starts.len(), 3, "expected 3 turns across crash recovery: {turn_starts:?}");
    let recovered = &turn_starts[1]["params"];
    assert_eq!(recovered["input"][0]["text"], "queued before crash");
    assert_eq!(recovered["model"], "custom-m", "leftover queued turn must keep pre-crash model: {recovered}");
    assert_eq!(recovered["effort"], "high", "leftover queued turn must keep pre-crash effort: {recovered}");
    assert_eq!(
        recovered["sandboxPolicy"]["type"],
        "workspaceWrite",
        "leftover queued turn must keep pre-crash sandboxPolicy: {recovered}"
    );

    let settings = runs.codex_handle(&id).expect("live").shared.lock().unwrap().settings.clone();
    assert_eq!(settings["model"], "custom-m", "{settings}");

    retire_if_live(&runs, &id).await;
}

/// Empty strings and `null` values in preserved settings or message params are
/// never treated as valid values and never written into `turn/start`; chat
/// sessions never backfill `sandboxPolicy`; explicit same-model turns still
/// keep `effort`, while explicit `effort` overrides it.
#[test]
fn effective_turn_params_filters_empty_and_null_and_respects_chat_and_model_change() {
    use super::driver_io::{apply_reopened_settings, apply_turn_ack_settings, effective_turn_params, PreservedSettings};

    // 1. Empty strings and nulls in old state.settings do not become preserved settings.
    let mut empty_state = State {
        settings: json!({"model": "", "effort": "  ", "sandboxPolicy": null}),
        ..State::default()
    };
    apply_reopened_settings(
        &mut empty_state,
        &json!({"model": "default-m", "reasoningEffort": "low", "sandbox": {"type": "readOnly"}}),
    );
    assert!(empty_state.preserved_settings.is_none());
    assert_eq!(empty_state.settings["model"], "default-m");

    // 2. Empty strings and nulls in message params are stripped and replaced by valid preserved values.
    let preserved = PreservedSettings {
        model: Some("custom-m".into()),
        effort: Some("high".into()),
        sandbox_policy: Some(json!({"type": "workspaceWrite"})),
    };
    let dirty_params = json!({
        "input": [{"type": "text", "text": "hi"}],
        "model": "",
        "effort": null,
        "sandboxPolicy": ""
    });
    let non_chat = effective_turn_params(&dirty_params, Some(&preserved), false);
    assert_eq!(non_chat["model"], "custom-m");
    assert_eq!(non_chat["effort"], "high");
    assert_eq!(non_chat["sandboxPolicy"]["type"], "workspaceWrite");

    // 3. Empty/null preserved values are never written into turn/start even if loaded from disk.
    let blank_preserved = PreservedSettings {
        model: Some("".into()),
        effort: Some("   ".into()),
        sandbox_policy: Some(json!({"type": ""})),
    };
    let stripped = effective_turn_params(&dirty_params, Some(&blank_preserved), false);
    assert!(stripped.get("model").is_none(), "{stripped}");
    assert!(stripped.get("effort").is_none(), "{stripped}");
    assert!(stripped.get("sandboxPolicy").is_none(), "{stripped}");

    // 4. Chat sessions do not backfill sandboxPolicy, but still backfill model and effort.
    let chat_params = effective_turn_params(&json!({"input": []}), Some(&preserved), true);
    assert_eq!(chat_params["model"], "custom-m");
    assert_eq!(chat_params["effort"], "high");
    assert!(chat_params.get("sandboxPolicy").is_none(), "chat must not backfill sandboxPolicy: {chat_params}");

    // 5. Same explicit model keeps preserved effort; explicit new model with explicit effort uses both.
    let same_model = effective_turn_params(&json!({"input": [], "model": "custom-m"}), Some(&preserved), false);
    assert_eq!(same_model["model"], "custom-m");
    assert_eq!(same_model["effort"], "high");

    let new_model_with_effort = effective_turn_params(
        &json!({"input": [], "model": "other-m", "effort": "medium"}),
        Some(&preserved),
        false,
    );
    assert_eq!(new_model_with_effort["model"], "other-m");
    assert_eq!(new_model_with_effort["effort"], "medium");

    // 6. When old state had custom-m with effort: null, thread/resume default effort must not leak in.
    let mut no_effort_state = State {
        settings: json!({"model": "custom-m", "effort": null, "sandboxPolicy": {"type": "workspaceWrite"}}),
        ..State::default()
    };
    apply_reopened_settings(
        &mut no_effort_state,
        &json!({"model": "default-m", "reasoningEffort": "low", "sandbox": {"type": "readOnly"}}),
    );
    assert_eq!(no_effort_state.settings["model"], "custom-m");
    assert!(no_effort_state.settings["effort"].is_null(), "{}", no_effort_state.settings);
    assert_eq!(no_effort_state.settings["sandboxPolicy"]["type"], "workspaceWrite");
    let turn_after = effective_turn_params(&json!({"input": []}), no_effort_state.preserved_settings.as_ref(), false);
    assert_eq!(turn_after["model"], "custom-m");
    assert!(turn_after.get("effort").is_none(), "{turn_after}");

    // 7. Ack clears preserved_settings after applying effective settings.
    apply_turn_ack_settings(&mut no_effort_state, &json!({"input": []}), false);
    assert!(no_effort_state.preserved_settings.is_none());
    assert_eq!(no_effort_state.settings["model"], "custom-m");
}

/// On a live session (no respawn), switching `model` without naming `effort`
/// keeps the existing `state.settings["effort"]` (matching Codex's
/// `CollaborationMode::with_updates`), so an active-turn steer with that effort
/// is allowed and a subsequent MCP respawn backfills the effort Codex was
/// actually using. By contrast, on the first post-respawn turn that switches
/// models without `effort` (where the pre-respawn effort was withheld),
/// `state.settings["effort"]` is cleared to `null`.
#[tokio::test]
async fn ack_retains_effort_on_live_model_switch_and_clears_withheld_post_respawn_effort() {
    use super::driver_io::{apply_turn_ack_settings, PreservedSettings};

    // 1. Unit check: live session (`preserved_settings == None`) keeps `effort`.
    let mut live_state = State {
        settings: json!({"model": "custom-m", "effort": "high", "sandboxPolicy": {"type": "workspaceWrite"}}),
        ..State::default()
    };
    apply_turn_ack_settings(&mut live_state, &json!({"input": [], "model": "other-m"}), false);
    assert_eq!(live_state.settings["model"], "other-m");
    assert_eq!(live_state.settings["effort"], "high");
    assert_eq!(live_state.settings["sandboxPolicy"]["type"], "workspaceWrite");

    // 2. Unit check: post-respawn turn (`preserved_settings == Some`) switching
    //    model without `effort` clears the withheld pre-respawn effort to null.
    let mut respawned_state = State {
        settings: json!({"model": "custom-m", "effort": "high", "sandboxPolicy": {"type": "workspaceWrite"}}),
        preserved_settings: Some(PreservedSettings {
            model: Some("custom-m".into()),
            effort: Some("high".into()),
            sandbox_policy: Some(json!({"type": "workspaceWrite"})),
        }),
        ..State::default()
    };
    apply_turn_ack_settings(&mut respawned_state, &json!({"input": [], "model": "other-m"}), false);
    assert!(respawned_state.preserved_settings.is_none());
    assert_eq!(respawned_state.settings["model"], "other-m");
    assert!(respawned_state.settings["effort"].is_null(), "{}", respawned_state.settings);
    assert_eq!(respawned_state.settings["sandboxPolicy"]["type"], "workspaceWrite");

    // 3. Driver check: steering a message with the retained effort during a
    //    live turn that switched model without naming `effort` succeeds.
    let mut h = Harness::new().await;
    h.driver.state.settings =
        json!({"model": "custom-m", "effort": "high", "sandboxPolicy": {"type": "workspaceWrite"}});
    let switch_opts = SendOptions {
        model: Some("other-m".into()),
        ..SendOptions::default()
    };
    let first = h.enqueue_with("switch model", &switch_opts).await;
    h.driver.submit(0, false).await.unwrap();
    let req = h.request().await;
    assert_eq!(req["params"]["model"], "other-m");
    assert!(req["params"].get("effort").is_none());
    h.event(json!({"method":"turn/started","params":{"threadId":"test-thread","turn":{"id":"turn-1","status":"inProgress"}}}))
        .await;
    h.event(json!({"id":format!("start:{first}"),"result":{"turn":{"id":"turn-1","status":"inProgress"}}}))
        .await;
    assert_eq!(h.driver.state.settings["model"], "other-m");
    assert_eq!(h.driver.state.settings["effort"], "high");

    let steer_opts = SendOptions {
        model: Some("other-m".into()),
        effort: Some("high".into()),
        ..SendOptions::default()
    };
    let steer_id = h.enqueue_with("steer same effort", &steer_opts).await;
    let (reply, rx) = oneshot::channel();
    h.driver
        .command(Cmd::Queue {
            id: steer_id.clone(),
            steer: true,
            reply,
        })
        .await
        .unwrap();
    let steer_req = h.request().await;
    assert_eq!(steer_req["method"], "turn/steer");
    h.event(json!({"id":format!("steer:{steer_id}"),"result":{"turnId":"turn-1"}}))
        .await;
    assert_eq!(rx.await.unwrap(), QueueOutcome::Done);
}

/// End-to-end fake-CLI test: switching `model` without `effort` on a live
/// session retains `effort`, and a subsequent MCP refresh respawn backfills
/// both the new model and the retained effort onto a model-less turn.
#[tokio::test]
async fn codex_live_model_switch_retains_effort_across_subsequent_mcp_respawn() {
    let home = tempfile::tempdir().expect("tempdir");
    let work = home.path().join("work");
    std::fs::create_dir_all(&work).expect("work");
    std::fs::write(
        work.join("thread-settings.json"),
        r#"{"model":"default-m","reasoningEffort":"low","sandbox":{"type":"readOnly"}}"#,
    )
    .expect("thread settings");

    let deco = ExtraCodexDecoration::new();
    let (_guard, registry) = fake_codex_registry_with_decoration(home.path(), "default", deco);
    let providers = codex_only(&registry);
    let runs = codex(&providers).clone();
    runs.set_retire_graces(Duration::from_millis(200), Duration::from_millis(200));

    let codex_provider = providers.provider::<Codex>().expect("Codex");
    let initial_options = SendOptions {
        model: Some("custom-m".into()),
        effort: Some("high".into()),
        permission: Some("auto".into()),
        ..SendOptions::default()
    };
    let id = codex_provider
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: work.to_str().unwrap(),
                text: "turn 1",
                options: &initial_options,
            },
        )
        .await
        .expect("start codex");
    wait_until_idle(&runs, &id).await;

    // Turn 2 on the same live process switches model without naming effort;
    // hold turn 2 in flight so turn 3 queues and triggers an MCP respawn.
    std::fs::write(work.join("sleep.txt"), "1.0").expect("sleep");
    let switch_options = SendOptions {
        model: Some("other-m".into()),
        ..SendOptions::default()
    };
    codex_provider
        .run()
        .send(
            providers.gate(),
            SendTo {
                id: &id,
                cwd: Some(work.to_str().unwrap()),
                text: "turn 2 live switch",
                options: &switch_options,
            },
        )
        .await
        .expect("send turn 2");
    for _ in 0..200 {
        if runs
            .codex_handle(&id)
            .is_some_and(|h| h.state().phase == Phase::Working && h.state().queued == 0)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let mid_settings = runs.codex_handle(&id).expect("live").shared.lock().unwrap().settings.clone();
    assert_eq!(mid_settings["model"], "other-m", "{mid_settings}");
    assert_eq!(mid_settings["effort"], "high", "live model switch must retain effort: {mid_settings}");

    // Queue turn 3 without model/effort and trigger an MCP respawn.
    codex_provider
        .run()
        .send(
            providers.gate(),
            SendTo {
                id: &id,
                cwd: Some(work.to_str().unwrap()),
                text: "turn 3 after respawn",
                options: &SendOptions::default(),
            },
        )
        .await
        .expect("queue turn 3");
    let spawns_before = spawn_count(&work);
    providers.renew_extra_mcp(&[]).await;
    std::fs::remove_file(work.join("sleep.txt")).expect("remove sleep");

    for _ in 0..300 {
        if spawn_count(&work) == spawns_before + 1
            && runs
                .codex_handle(&id)
                .is_some_and(|h| h.state().phase == Phase::Idle && h.state().queued == 0)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(spawn_count(&work), spawns_before + 1);

    let requests = read_stdin_requests(&work);
    let turn_starts: Vec<&Value> = requests.iter().filter(|r| r["method"] == "turn/start").collect();
    assert_eq!(turn_starts.len(), 3, "{turn_starts:?}");
    let turn3 = &turn_starts[2]["params"];
    assert_eq!(turn3["model"], "other-m", "{turn3}");
    assert_eq!(turn3["effort"], "high", "subsequent respawn must backfill retained effort: {turn3}");
    assert_eq!(turn3["sandboxPolicy"]["type"], "workspaceWrite", "{turn3}");

    retire_if_live(&runs, &id).await;
}
