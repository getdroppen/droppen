//! The permission mode agy runs a session in, as the row reports it: Turbo
//! when the session was started with it, else the mode agy published.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use droppen_acp::protocol::{session_modes, ConfigOption};
use droppen_provider::models::TURBO_PERMISSION;
use droppen_provider::{ApplyOutcome, Provider};
use droppen_sessions::Source;
use serde_json::json;
use tokio::sync::mpsc;

use super::{setup_providers, Handle, State};

fn mode_select(current: &str) -> Vec<ConfigOption> {
    vec![serde_json::from_value(json!({
        "id": "mode", "name": "Mode", "category": "mode", "type": "select", "currentValue": current,
        "options": [{"value": "default", "name": "Default"}, {"value": "plan", "name": "Plan"}]
    }))
    .unwrap()]
}

/// Every mode agy publishes reads back as its own id; Turbo, which agy does
/// not publish as a mode, outranks it; and a session agy has said nothing
/// about has no mode.
#[test]
fn the_row_reports_turbo_or_the_mode_agy_runs_in() {
    let (tx, _rx) = mpsc::unbounded_channel();
    let shared = Arc::new(Mutex::new(State::default()));
    let handle = Handle::new(tx, shared.clone());
    assert_eq!(handle.state().permission_mode, None);

    for current in ["default", "plan"] {
        *shared.lock().unwrap() = State::opened(mode_select(current), None, Vec::new(), false, None);
        assert_eq!(handle.state().permission_mode.as_deref(), Some(current), "a mode select, {current}");
        *shared.lock().unwrap() = State::opened(mode_select(current), None, Vec::new(), true, None);
        assert_eq!(handle.state().permission_mode.as_deref(), Some(TURBO_PERMISSION), "Turbo over {current}");
    }
    let legacy = session_modes(&json!({"modes": {"currentModeId": "plan", "availableModes": [{"id": "plan", "name": "Plan"}]}}));
    *shared.lock().unwrap() = State::opened(Vec::new(), legacy, Vec::new(), false, None);
    assert_eq!(handle.state().permission_mode.as_deref(), Some("plan"), "legacy modes");
    assert_eq!(handle.state().requested_permission_mode, None, "agy does not set requestedPermissionMode");
    assert_eq!(handle.state().scheduled, None, "agy schedules nothing this server sees");
}

/// The default answer of the trait: agy is not wired to apply settings now,
/// and is told nothing.
#[tokio::test]
async fn applying_settings_to_an_agy_session_is_not_needed() {
    let home = tempfile::tempdir().unwrap();
    let (_paths, _accounts, providers, _alerts) = setup_providers(home.path(), Duration::from_secs(1));
    assert_eq!(providers.apply_settings(Source::Agy, "any-session").await, ApplyOutcome::NotNeeded);
}

#[derive(Default)]
struct LiveStoredPicks(Mutex<Option<String>>);

impl LiveStoredPicks {
    fn set(&self, permission: Option<&str>) {
        *self.0.lock().unwrap() = permission.map(str::to_owned);
    }
}

impl droppen_provider::PermissionPicks for LiveStoredPicks {
    fn fell_back(&self, _source: Source, _id: &str, permission: &str) {
        self.set(Some(permission));
    }

    fn matches_permission(&self, _source: Source, _id: &str, permission: &str) -> bool {
        self.0.lock().unwrap().as_deref() == Some(permission)
    }

    fn stored_permission(&self, _source: Source, _id: &str) -> Option<String> {
        self.0.lock().unwrap().clone()
    }
}

fn prompt_entries(log: &std::path::Path) -> Vec<(String, String, bool)> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|entry| entry["cmd"] == "prompt")
        .map(|entry| {
            (
                entry["text"].as_str().unwrap_or_default().to_string(),
                entry["mode"].as_str().unwrap_or_default().to_string(),
                entry["turbo"].as_bool().unwrap_or(false),
            )
        })
        .collect()
}

/// Between-turns change from `turbo` to `plan`: the next permission-less
/// message exits Turbo and runs in `plan`.
#[tokio::test]
async fn live_agy_between_turns_permission_change_exits_turbo_and_sets_plan() {
    let home = tempfile::tempdir().unwrap();
    let bin = home.path().join("bin");
    let work = home.path().join("work");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    let log = home.path().join("agy-log.jsonl");
    let agy_bin = super::install_driver_fake_agy(&bin, &log, None);
    let _bin_guard = crate::testing::AgyBinGuard::for_home(home.path(), &agy_bin);

    let (_paths, _accounts, providers, _alerts) = setup_providers(home.path(), Duration::from_secs(1));
    let stored = Arc::new(LiveStoredPicks::default());
    providers.injections().host.attach_picks(stored.clone());
    let agy = providers.provider::<crate::Agy>().expect("agy");
    let work_str = work.to_string_lossy().into_owned();

    stored.set(Some(TURBO_PERMISSION));
    let id = agy
        .run()
        .start(
            providers.gate(),
            droppen_provider::StartAt {
                cwd: &work_str,
                text: "turn 1 turbo",
                options: &droppen_provider::SendOptions {
                    permission: Some(TURBO_PERMISSION.into()),
                    ..Default::default()
                },
            },
        )
        .await
        .expect("start");
    super::wait_for("turn 1 idle", || {
        agy.run().resident(&id).is_some_and(|s| s.phase == droppen_provider::Phase::Idle)
    })
    .await;

    stored.set(Some("plan"));
    providers.permission_picked(Source::Agy, &id, "plan");
    agy.run()
        .send(
            providers.gate(),
            droppen_provider::SendTo {
                id: &id,
                text: "turn 2 plan",
                cwd: None,
                options: &droppen_provider::SendOptions::default(),
            },
        )
        .await
        .expect("send turn 2");
    super::wait_for("turn 2 logged", || prompt_entries(&log).len() == 2).await;
    super::wait_for("turn 2 idle", || {
        agy.run().resident(&id).is_some_and(|s| s.phase == droppen_provider::Phase::Idle)
    })
    .await;

    let entries = prompt_entries(&log);
    assert_eq!(entries[0], ("turn 1 turbo".into(), "auto".into(), true));
    assert_eq!(entries[1], ("turn 2 plan".into(), "plan".into(), false));
    assert_eq!(agy.run().resident(&id).unwrap().permission_mode.as_deref(), Some("plan"));
}

/// Mid-turn change from `turbo` to `plan` followed by a permission-less send:
/// once turn 1 ends, turn 2 exits Turbo and runs in `plan`.
#[tokio::test]
async fn live_agy_mid_turn_permission_change_applies_to_next_permissionless_send() {
    let home = tempfile::tempdir().unwrap();
    let bin = home.path().join("bin");
    let work = home.path().join("work");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    let log = home.path().join("agy-log.jsonl");
    let agy_bin = super::install_driver_fake_agy(&bin, &log, None);
    let _bin_guard = crate::testing::AgyBinGuard::for_home(home.path(), &agy_bin);

    let (_paths, _accounts, providers, _alerts) = setup_providers(home.path(), Duration::from_secs(1));
    let stored = Arc::new(LiveStoredPicks::default());
    providers.injections().host.attach_picks(stored.clone());
    let agy = providers.provider::<crate::Agy>().expect("agy");
    let work_str = work.to_string_lossy().into_owned();

    stored.set(Some(TURBO_PERMISSION));
    let id = agy
        .run()
        .start(
            providers.gate(),
            droppen_provider::StartAt {
                cwd: &work_str,
                text: "HOLD_TURN turn 1",
                options: &droppen_provider::SendOptions {
                    permission: Some(TURBO_PERMISSION.into()),
                    ..Default::default()
                },
            },
        )
        .await
        .expect("start");
    super::wait_for("turn 1 working", || prompt_entries(&log).len() == 1).await;

    stored.set(Some("plan"));
    providers.permission_picked(Source::Agy, &id, "plan");
    let sent = agy
        .run()
        .send(
            providers.gate(),
            droppen_provider::SendTo {
                id: &id,
                text: "turn 2 mid-turn",
                cwd: None,
                options: &droppen_provider::SendOptions::default(),
            },
        )
        .await
        .expect("queue turn 2");
    assert!(sent.queued);

    std::fs::write(work.join("release_turn"), "").unwrap();
    super::wait_for("turn 2 logged", || prompt_entries(&log).len() == 2).await;
    super::wait_for("turn 2 idle", || {
        agy.run().resident(&id).is_some_and(|s| s.phase == droppen_provider::Phase::Idle)
    })
    .await;

    let entries = prompt_entries(&log);
    assert!(entries[0].2);
    assert_eq!(entries[1], ("turn 2 mid-turn".into(), "plan".into(), false));
}

/// A permission-less message queued while stored pick is `turbo` (so its
/// enqueue-time `picks.permission` was `turbo`) tightens to `plan` when the
/// user changes the stored pick before turn 1 finishes.
#[tokio::test]
async fn live_agy_queued_permissionless_message_tightens_after_later_pick_change() {
    let home = tempfile::tempdir().unwrap();
    let bin = home.path().join("bin");
    let work = home.path().join("work");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    let log = home.path().join("agy-log.jsonl");
    let agy_bin = super::install_driver_fake_agy(&bin, &log, None);
    let _bin_guard = crate::testing::AgyBinGuard::for_home(home.path(), &agy_bin);

    let (_paths, _accounts, providers, _alerts) = setup_providers(home.path(), Duration::from_secs(1));
    let stored = Arc::new(LiveStoredPicks::default());
    providers.injections().host.attach_picks(stored.clone());
    let agy = providers.provider::<crate::Agy>().expect("agy");
    let work_str = work.to_string_lossy().into_owned();

    stored.set(Some(TURBO_PERMISSION));
    let id = agy
        .run()
        .start(
            providers.gate(),
            droppen_provider::StartAt {
                cwd: &work_str,
                text: "HOLD_TURN turn 1",
                options: &droppen_provider::SendOptions {
                    permission: Some(TURBO_PERMISSION.into()),
                    ..Default::default()
                },
            },
        )
        .await
        .expect("start");
    super::wait_for("turn 1 working", || prompt_entries(&log).len() == 1).await;

    // Queue permission-less message carrying enqueue-time picks = turbo.
    let queued_opts = droppen_provider::SendOptions {
        picks: droppen_provider::Picks {
            permission: Some(TURBO_PERMISSION.into()),
            ..Default::default()
        },
        ..Default::default()
    };
    let sent = agy
        .run()
        .send(
            providers.gate(),
            droppen_provider::SendTo {
                id: &id,
                text: "queued while turbo",
                cwd: None,
                options: &queued_opts,
            },
        )
        .await
        .expect("queue turn 2");
    assert!(sent.queued);

    // User tightens stored pick to plan before turn 1 ends.
    stored.set(Some("plan"));
    std::fs::write(work.join("release_turn"), "").unwrap();
    super::wait_for("turn 2 logged", || prompt_entries(&log).len() == 2).await;
    super::wait_for("turn 2 idle", || {
        agy.run().resident(&id).is_some_and(|s| s.phase == droppen_provider::Phase::Idle)
    })
    .await;

    let entries = prompt_entries(&log);
    assert!(entries[0].2);
    assert_eq!(entries[1], ("queued while turbo".into(), "plan".into(), false));
}

/// Preserves Antigravity's existing new-message safe→turbo switching, while
/// ensuring an already-queued message does NOT widen when stored pick later
/// becomes `turbo`. Also confirms no-stored-pick and explicit permission stay
/// unchanged.
#[tokio::test]
async fn live_agy_preserves_new_message_safe_to_turbo_and_blocks_queued_widening() {
    let home = tempfile::tempdir().unwrap();
    let bin = home.path().join("bin");
    let work = home.path().join("work");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    let log = home.path().join("agy-log.jsonl");
    let agy_bin = super::install_driver_fake_agy(&bin, &log, None);
    let _bin_guard = crate::testing::AgyBinGuard::for_home(home.path(), &agy_bin);

    let (_paths, _accounts, providers, _alerts) = setup_providers(home.path(), Duration::from_secs(1));
    let stored = Arc::new(LiveStoredPicks::default());
    providers.injections().host.attach_picks(stored.clone());
    let agy = providers.provider::<crate::Agy>().expect("agy");
    let work_str = work.to_string_lossy().into_owned();

    // Start in auto with no stored pick.
    let id = agy
        .run()
        .start(
            providers.gate(),
            droppen_provider::StartAt {
                cwd: &work_str,
                text: "HOLD_TURN turn 1",
                options: &droppen_provider::SendOptions::default(),
            },
        )
        .await
        .expect("start");
    super::wait_for("turn 1 working", || prompt_entries(&log).len() == 1).await;

    // Queue permission-less message while still safe (no stored pick).
    agy.run()
        .send(
            providers.gate(),
            droppen_provider::SendTo {
                id: &id,
                text: "queued before turbo",
                cwd: None,
                options: &droppen_provider::SendOptions::default(),
            },
        )
        .await
        .expect("queue turn 2");

    // Stored pick changes to turbo AFTER turn 2 was already queued.
    stored.set(Some(TURBO_PERMISSION));
    std::fs::write(work.join("release_turn"), "").unwrap();
    super::wait_for("turn 2 logged", || prompt_entries(&log).len() == 2).await;
    super::wait_for("turn 2 idle", || {
        agy.run().resident(&id).is_some_and(|s| s.phase == droppen_provider::Phase::Idle)
    })
    .await;

    // Queued message stayed safe (did not widen).
    let entries = prompt_entries(&log);
    assert_eq!(entries[1], ("queued before turbo".into(), "auto".into(), false));

    // A NEW message sent after stored pick is turbo (carrying options.picks = turbo)
    // preserves existing Antigravity safe->turbo switching.
    agy.run()
        .send(
            providers.gate(),
            droppen_provider::SendTo {
                id: &id,
                text: "new message into turbo",
                cwd: None,
                options: &droppen_provider::SendOptions {
                    picks: droppen_provider::Picks {
                        permission: Some(TURBO_PERMISSION.into()),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            },
        )
        .await
        .expect("send turn 3");
    super::wait_for("turn 3 logged", || prompt_entries(&log).len() == 3).await;
    super::wait_for("turn 3 idle", || {
        agy.run().resident(&id).is_some_and(|s| s.phase == droppen_provider::Phase::Idle)
    })
    .await;

    let entries = prompt_entries(&log);
    assert_eq!(entries[2].0, "new message into turbo");
    assert!(entries[2].2, "new message preserves safe->turbo switching");
}
