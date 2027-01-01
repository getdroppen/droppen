//! The permission mode an ACP agent runs a session in, as the row reports it.

use super::*;

/// The row reports the agent's mode by the id the agent published, which is
/// the id the picker offers: a `mode` select's current value, else a legacy
/// `modes` block's, and nothing from an agent that has said neither.
#[test]
fn the_row_reports_the_agent_s_current_mode_by_its_own_id() {
    let (tx, _rx) = mpsc::unbounded_channel();
    let handle = Handle::new(tx, "a", None);
    assert_eq!(handle.state().permission_mode, None, "an agent that has said nothing has no mode");

    let modes = |current: &str| {
        protocol::session_modes(&json!({"modes": {"currentModeId": current, "availableModes": [
            {"id": "default", "name": "Default"}, {"id": "plan", "name": "Plan"}, {"id": "yolo", "name": "YOLO"}
        ]}}))
    };
    for current in ["default", "plan", "yolo"] {
        *handle.shared().lock().unwrap() = driver::State::opened(Vec::new(), modes(current), None);
        assert_eq!(handle.state().permission_mode.as_deref(), Some(current), "legacy modes, {current}");
    }

    let select = |current: &str| -> Vec<ConfigOption> {
        vec![serde_json::from_value(json!({
            "id": "mode", "name": "Mode", "category": "mode", "type": "select", "currentValue": current,
            "options": [{"value": "ask", "name": "Ask"}, {"value": "code", "name": "Code"}]
        }))
        .unwrap()]
    };
    for current in ["ask", "code"] {
        // The select outranks a legacy block that disagrees with it.
        *handle.shared().lock().unwrap() = driver::State::opened(select(current), modes("plan"), None);
        assert_eq!(handle.state().permission_mode.as_deref(), Some(current), "a mode select, {current}");
    }
    assert_eq!(handle.state().requested_permission_mode, None, "ACP does not set requestedPermissionMode");
    assert_eq!(handle.state().scheduled, None, "an ACP agent schedules nothing this server sees");
}

/// The default answer of the trait: an agent takes its mode before the next
/// turn, so there is nothing to apply and nothing is sent to it.
#[tokio::test]
async fn applying_settings_to_an_acp_session_is_not_needed() {
    let home = tempfile::tempdir().unwrap();
    let acp = acp_alone(home.path());
    assert_eq!(
        acp.providers.apply_settings(Source::Acp, "any-session").await,
        droppen_provider::ApplyOutcome::NotNeeded
    );
}

#[derive(Default)]
struct LiveStoredPicks {
    permission: std::sync::Mutex<Option<String>>,
    cleared_stale: std::sync::Mutex<Vec<droppen_provider::StalePicks>>,
}

impl LiveStoredPicks {
    fn set(&self, permission: Option<&str>) {
        *self.permission.lock().unwrap() = permission.map(str::to_owned);
    }

    fn cleared(&self) -> Vec<droppen_provider::StalePicks> {
        self.cleared_stale.lock().unwrap().clone()
    }
}

impl droppen_provider::PermissionPicks for LiveStoredPicks {
    fn fell_back(&self, _source: Source, _id: &str, permission: &str) {
        self.set(Some(permission));
    }

    fn matches_permission(&self, _source: Source, _id: &str, permission: &str) -> bool {
        self.permission.lock().unwrap().as_deref() == Some(permission)
    }

    fn stored_permission(&self, _source: Source, _id: &str) -> Option<String> {
        self.permission.lock().unwrap().clone()
    }

    fn clear_stale_picks(&self, _source: Source, _id: &str, stale: &droppen_provider::StalePicks) {
        self.cleared_stale.lock().unwrap().push(stale.clone());
        let mut held = self.permission.lock().unwrap();
        if stale.permission.as_deref().is_some() && held.as_deref() == stale.permission.as_deref() {
            *held = None;
        }
    }
}

fn acp_call_log(workdir: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(workdir.join("agent-calls.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .collect()
}

fn mode_set_values(workdir: &Path) -> Vec<String> {
    acp_call_log(workdir)
        .into_iter()
        .filter_map(|entry| match entry["method"].as_str() {
            Some("session/set_config_option") if entry["params"]["configId"] == "mode" => {
                entry["params"]["value"].as_str().map(str::to_owned)
            }
            Some("session/set_mode") => entry["params"]["modeId"].as_str().map(str::to_owned),
            _ => None,
        })
        .collect()
}

fn prompt_count(workdir: &Path) -> usize {
    acp_call_log(workdir)
        .into_iter()
        .filter(|entry| entry["method"] == "session/prompt")
        .count()
}

async fn wait_acp_idle(runs: &AcpRuns, id: &str) {
    until("acp session idle", || {
        runs.acp_handle(id).is_some_and(|handle| handle.state().phase == droppen_provider::Phase::Idle)
    })
    .await;
}

/// Changing stored permission from `yolo` to `plan` between turns causes the
/// next permission-less message on the live ACP process to switch to `plan`.
#[tokio::test]
async fn live_acp_between_turns_permission_change_applies_to_permissionless_send() {
    let home = tempfile::tempdir().expect("tempdir");
    let state = acp_alone(home.path());
    let runs = acp_of(&state);
    let stored = Arc::new(LiveStoredPicks::default());
    runs.host.attach_picks(stored.clone());
    let workdir = workdirs(home.path(), &["work"]).remove(0);
    configure_fake(&state.paths, home.path(), "fake", "FAKE_AGENT_EXTRA_MODES=yolo");

    stored.set(Some("yolo"));
    let start_opts = SendOptions {
        permission: Some("yolo".into()),
        ..SendOptions::default()
    };
    let id = runs
        .acp_start(state.providers.gate(), "fake", workdir.to_str().unwrap(), "turn 1", &start_opts)
        .await
        .expect("start in yolo");
    wait_acp_idle(&runs, &id).await;
    assert_eq!(runs.acp_handle(&id).unwrap().state().permission_mode.as_deref(), Some("yolo"));

    stored.set(Some("plan"));
    state.providers.permission_picked(Source::Acp, &id, "plan");

    let sent = runs
        .acp_send(state.providers.gate(), &id, "turn 2 without permission", &SendOptions::default())
        .await
        .expect("send turn 2");
    assert!(!sent.queued);
    wait_acp_idle(&runs, &id).await;

    assert_eq!(mode_set_values(&workdir), vec!["yolo", "plan"]);
    assert_eq!(runs.acp_handle(&id).unwrap().state().permission_mode.as_deref(), Some("plan"));
}

/// Changing stored permission mid-turn from `yolo` to `plan`, then sending a
/// permission-less message while turn 1 is still running, switches to `plan`
/// before turn 2 runs.
#[tokio::test]
async fn live_acp_mid_turn_permission_change_applies_to_next_permissionless_send() {
    let home = tempfile::tempdir().expect("tempdir");
    let state = acp_alone(home.path());
    let runs = acp_of(&state);
    let stored = Arc::new(LiveStoredPicks::default());
    runs.host.attach_picks(stored.clone());
    let workdir = workdirs(home.path(), &["work"]).remove(0);
    configure_fake(
        &state.paths,
        home.path(),
        "fake",
        "FAKE_AGENT_EXTRA_MODES=yolo\nFAKE_AGENT_HOLD_WHILE=session/prompt=hold",
    );

    let hold = workdir.join("hold");
    std::fs::write(&hold, "").expect("hold marker");
    stored.set(Some("yolo"));
    let start_opts = SendOptions {
        permission: Some("yolo".into()),
        ..SendOptions::default()
    };
    let id = runs
        .acp_start(state.providers.gate(), "fake", workdir.to_str().unwrap(), "turn 1", &start_opts)
        .await
        .expect("start in yolo");
    until("turn 1 prompt received", || prompt_count(&workdir) == 1).await;

    stored.set(Some("plan"));
    let sent = runs
        .acp_send(state.providers.gate(), &id, "turn 2 mid-turn", &SendOptions::default())
        .await
        .expect("queue turn 2");
    assert!(sent.queued);

    std::fs::remove_file(&hold).expect("release hold");
    until("turn 2 completed", || prompt_count(&workdir) == 2).await;
    wait_acp_idle(&runs, &id).await;

    assert_eq!(mode_set_values(&workdir), vec!["yolo", "plan"]);
    assert_eq!(runs.acp_handle(&id).unwrap().state().permission_mode.as_deref(), Some("plan"));
}

/// A permission-less message queued while stored pick is `yolo` picks up a
/// subsequent change to `plan` before it runs when turn 1 ends.
#[tokio::test]
async fn live_acp_queued_permissionless_message_picks_up_later_permission_change() {
    let home = tempfile::tempdir().expect("tempdir");
    let state = acp_alone(home.path());
    let runs = acp_of(&state);
    let stored = Arc::new(LiveStoredPicks::default());
    runs.host.attach_picks(stored.clone());
    let workdir = workdirs(home.path(), &["work"]).remove(0);
    configure_fake(
        &state.paths,
        home.path(),
        "fake",
        "FAKE_AGENT_EXTRA_MODES=yolo\nFAKE_AGENT_HOLD_WHILE=session/prompt=hold",
    );

    let hold = workdir.join("hold");
    std::fs::write(&hold, "").expect("hold marker");
    stored.set(Some("yolo"));
    let start_opts = SendOptions {
        permission: Some("yolo".into()),
        ..SendOptions::default()
    };
    let id = runs
        .acp_start(state.providers.gate(), "fake", workdir.to_str().unwrap(), "turn 1", &start_opts)
        .await
        .expect("start in yolo");
    until("turn 1 prompt received", || prompt_count(&workdir) == 1).await;

    let sent = runs
        .acp_send(state.providers.gate(), &id, "queued before change", &SendOptions::default())
        .await
        .expect("queue turn 2");
    assert!(sent.queued);

    stored.set(Some("plan"));
    std::fs::remove_file(&hold).expect("release hold");
    until("turn 2 completed", || prompt_count(&workdir) == 2).await;
    wait_acp_idle(&runs, &id).await;

    assert_eq!(mode_set_values(&workdir), vec!["yolo", "plan"]);
    assert_eq!(runs.acp_handle(&id).unwrap().state().permission_mode.as_deref(), Some("plan"));
}

/// Storing a dangerous mode (`yolo`) while the live ACP process is in a safe
/// mode (`default`) must NOT widen the live process on a permission-less send.
#[tokio::test]
async fn live_acp_stored_dangerous_never_widens_safe_process() {
    let home = tempfile::tempdir().expect("tempdir");
    let state = acp_alone(home.path());
    let runs = acp_of(&state);
    let stored = Arc::new(LiveStoredPicks::default());
    runs.host.attach_picks(stored.clone());
    let workdir = workdirs(home.path(), &["work"]).remove(0);
    configure_fake(&state.paths, home.path(), "fake", "FAKE_AGENT_EXTRA_MODES=yolo");

    let id = runs
        .acp_start(state.providers.gate(), "fake", workdir.to_str().unwrap(), "turn 1", &SendOptions::default())
        .await
        .expect("start in default");
    wait_acp_idle(&runs, &id).await;
    assert_eq!(runs.acp_handle(&id).unwrap().state().permission_mode.as_deref(), Some("default"));

    stored.set(Some("yolo"));
    runs.acp_send(state.providers.gate(), &id, "turn 2 must stay safe", &SendOptions::default())
        .await
        .expect("send turn 2");
    wait_acp_idle(&runs, &id).await;

    assert!(mode_set_values(&workdir).is_empty(), "must not widen safe live process to yolo");
    assert_eq!(runs.acp_handle(&id).unwrap().state().permission_mode.as_deref(), Some("default"));
}

/// With no stored pick, permission-less sends keep the running mode unchanged;
/// an explicit permission on the message still switches the live process.
#[tokio::test]
async fn live_acp_no_stored_pick_and_explicit_permission_unchanged() {
    let home = tempfile::tempdir().expect("tempdir");
    let state = acp_alone(home.path());
    let runs = acp_of(&state);
    let stored = Arc::new(LiveStoredPicks::default());
    runs.host.attach_picks(stored.clone());
    let workdir = workdirs(home.path(), &["work"]).remove(0);
    configure_fake(&state.paths, home.path(), "fake", "FAKE_AGENT_EXTRA_MODES=yolo");

    let start_opts = SendOptions {
        permission: Some("yolo".into()),
        ..SendOptions::default()
    };
    let id = runs
        .acp_start(state.providers.gate(), "fake", workdir.to_str().unwrap(), "turn 1", &start_opts)
        .await
        .expect("start in yolo");
    wait_acp_idle(&runs, &id).await;

    runs.acp_send(state.providers.gate(), &id, "turn 2 no pick", &SendOptions::default())
        .await
        .expect("send turn 2");
    wait_acp_idle(&runs, &id).await;
    assert_eq!(mode_set_values(&workdir), vec!["yolo"]);

    stored.set(Some("plan"));
    runs.acp_send(state.providers.gate(), &id, "turn 3 to plan", &SendOptions::default())
        .await
        .expect("send turn 3");
    wait_acp_idle(&runs, &id).await;
    assert_eq!(mode_set_values(&workdir), vec!["yolo", "plan"]);

    let explicit_yolo = SendOptions {
        permission: Some("yolo".into()),
        ..SendOptions::default()
    };
    runs.acp_send(state.providers.gate(), &id, "turn 4 explicit yolo", &explicit_yolo)
        .await
        .expect("send turn 4");
    wait_acp_idle(&runs, &id).await;
    assert_eq!(mode_set_values(&workdir), vec!["yolo", "plan", "yolo"]);
    assert_eq!(runs.acp_handle(&id).unwrap().state().permission_mode.as_deref(), Some("yolo"));
}

/// Safe-to-safe stored picks and unlisted custom modes must keep the live ACP
/// process unchanged so an agent-initiated switch (or unknown mode) is neither
/// reverted nor widened.
#[tokio::test]
async fn live_acp_safe_to_safe_and_unlisted_mode_keep_live() {
    let home = tempfile::tempdir().expect("tempdir");
    let state = acp_alone(home.path());
    let runs = acp_of(&state);
    let stored = Arc::new(LiveStoredPicks::default());
    runs.host.attach_picks(stored.clone());
    let workdir = workdirs(home.path(), &["work"]).remove(0);
    configure_fake(&state.paths, home.path(), "fake", "FAKE_AGENT_EXTRA_MODES=auto-approve");

    let id = runs
        .acp_start(state.providers.gate(), "fake", workdir.to_str().unwrap(), "turn 1", &SendOptions::default())
        .await
        .expect("start in default");
    wait_acp_idle(&runs, &id).await;
    assert_eq!(runs.acp_handle(&id).unwrap().state().permission_mode.as_deref(), Some("default"));

    // Stored safe mode ("plan") while live is another safe mode ("default"): keep live.
    stored.set(Some("plan"));
    runs.acp_send(state.providers.gate(), &id, "turn 2 safe-to-safe", &SendOptions::default())
        .await
        .expect("send turn 2");
    wait_acp_idle(&runs, &id).await;
    assert!(mode_set_values(&workdir).is_empty(), "safe-to-safe must not switch live ACP mode");

    // Unlisted custom mode ("auto-approve") while live is safe: keep live.
    stored.set(Some("auto-approve"));
    runs.acp_send(state.providers.gate(), &id, "turn 3 unlisted", &SendOptions::default())
        .await
        .expect("send turn 3");
    wait_acp_idle(&runs, &id).await;
    assert!(mode_set_values(&workdir).is_empty(), "unlisted mode must not widen safe live ACP process");
}

/// If the stored permission pick is no longer offered by the agent while the
/// live process is in a dangerous mode, every permission-less message is
/// refused (and dequeued), the stored pick stays intact so later messages are
/// also refused, and a queued message with an explicit safe mode still runs
/// immediately without stalling the queue.
#[tokio::test]
async fn live_acp_stale_stored_permission_refuses_turn_while_dangerous() {
    let home = tempfile::tempdir().expect("tempdir");
    let state = acp_alone(home.path());
    let runs = acp_of(&state);
    let stored = Arc::new(LiveStoredPicks::default());
    runs.host.attach_picks(stored.clone());
    let workdir = workdirs(home.path(), &["work"]).remove(0);
    configure_fake(
        &state.paths,
        home.path(),
        "fake",
        "FAKE_AGENT_EXTRA_MODES=yolo\nFAKE_AGENT_HOLD_WHILE=session/prompt=hold",
    );

    let hold = workdir.join("hold");
    std::fs::write(&hold, "").expect("hold marker");
    stored.set(Some("yolo"));
    let start_opts = SendOptions {
        permission: Some("yolo".into()),
        ..SendOptions::default()
    };
    let id = runs
        .acp_start(state.providers.gate(), "fake", workdir.to_str().unwrap(), "turn 1", &start_opts)
        .await
        .expect("start in yolo");
    until("turn 1 prompt received", || prompt_count(&workdir) == 1).await;

    stored.set(Some("removed-mode"));
    runs.acp_send(state.providers.gate(), &id, "refused 1", &SendOptions::default())
        .await
        .expect("queue refused 1");
    runs.acp_send(state.providers.gate(), &id, "refused 2", &SendOptions::default())
        .await
        .expect("queue refused 2");
    runs.acp_send(
        state.providers.gate(),
        &id,
        "explicit plan still runs",
        &SendOptions {
            permission: Some("plan".into()),
            ..SendOptions::default()
        },
    )
    .await
    .expect("queue explicit plan");

    std::fs::remove_file(&hold).expect("release hold");
    until("explicit plan ran without stalling queue", || prompt_count(&workdir) == 2).await;
    wait_acp_idle(&runs, &id).await;

    assert_eq!(prompt_count(&workdir), 2, "both permission-less turns must be refused while explicit plan runs");
    assert_eq!(mode_set_values(&workdir), vec!["yolo", "plan"]);
    assert!(
        stored.cleared().is_empty(),
        "stored stale pick must NOT be cleared while live process is dangerous"
    );
    assert_eq!(
        droppen_provider::PermissionPicks::stored_permission(stored.as_ref(), Source::Acp, &id).as_deref(),
        Some("removed-mode")
    );
    let notices = runs.host.session_notices(Source::Acp, &id);
    assert_eq!(notices.len(), 1, "repeated refusals must leave a single notice: {notices:?}");
    assert!(
        notices[0].starts_with("Skipped saved permission mode \"removed-mode\"") && notices[0].contains("yolo"),
        "unexpected ACP refusal notice: {:?}",
        notices[0]
    );
}
