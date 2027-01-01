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
struct LiveStoredPicks {
    permission: Mutex<Option<String>>,
    cleared_stale: Mutex<Vec<droppen_provider::StalePicks>>,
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

    // Queue a message carrying enqueue-time picks = turbo (explicit_permission = false),
    // then clear the stored pick before dequeue: still_matches drops the stale enqueue pick
    // so it must NOT widen into turbo.
    let _ = std::fs::remove_file(work.join("release_turn"));
    agy.run()
        .send(
            providers.gate(),
            droppen_provider::SendTo {
                id: &id,
                text: "HOLD_TURN turn 3 safe",
                cwd: None,
                options: &droppen_provider::SendOptions::default(),
            },
        )
        .await
        .expect("send turn 3");
    super::wait_for("turn 3 working", || prompt_entries(&log).len() == 3).await;

    agy.run()
        .send(
            providers.gate(),
            droppen_provider::SendTo {
                id: &id,
                text: "queued with turbo pick then cleared",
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
        .expect("queue turn 4");
    stored.set(None);
    std::fs::write(work.join("release_turn"), "").unwrap();
    super::wait_for("turn 4 logged", || prompt_entries(&log).len() == 4).await;
    super::wait_for("turn 4 idle", || {
        agy.run().resident(&id).is_some_and(|s| s.phase == droppen_provider::Phase::Idle)
    })
    .await;
    let entries = prompt_entries(&log);
    assert_eq!(entries[3], ("queued with turbo pick then cleared".into(), "auto".into(), false));

    // A NEW message sent after stored pick is turbo (carrying options.picks = turbo)
    // preserves existing Antigravity safe->turbo switching.
    stored.set(Some(TURBO_PERMISSION));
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
        .expect("send turn 5");
    super::wait_for("turn 5 logged", || prompt_entries(&log).len() == 5).await;
    super::wait_for("turn 5 idle", || {
        agy.run().resident(&id).is_some_and(|s| s.phase == droppen_provider::Phase::Idle)
    })
    .await;

    let entries = prompt_entries(&log);
    assert_eq!(entries[4].0, "new message into turbo");
    assert!(entries[4].2, "new message preserves safe->turbo switching");

    // Explicit permission on the message always wins even when stored pick is safe ("plan").
    stored.set(Some("plan"));
    agy.run()
        .send(
            providers.gate(),
            droppen_provider::SendTo {
                id: &id,
                text: "explicit turbo beats stored plan",
                cwd: None,
                options: &droppen_provider::SendOptions {
                    permission: Some(TURBO_PERMISSION.into()),
                    ..Default::default()
                },
            },
        )
        .await
        .expect("send explicit turbo");
    super::wait_for("turn 6 logged", || prompt_entries(&log).len() == 6).await;
    super::wait_for("turn 6 idle", || {
        agy.run().resident(&id).is_some_and(|s| s.phase == droppen_provider::Phase::Idle)
    })
    .await;
    let entries = prompt_entries(&log);
    assert_eq!(entries[5], ("explicit turbo beats stored plan".into(), "auto".into(), true));
}

/// Antigravity applies safe-to-safe stored picks and handles stale stored picks
/// by exiting Turbo (if active), clearing the stale pick with a notice, and
/// running safely.
#[tokio::test]
async fn live_agy_safe_to_safe_and_stale_stored_pick() {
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

    let id = agy
        .run()
        .start(
            providers.gate(),
            droppen_provider::StartAt {
                cwd: &work_str,
                text: "turn 1 auto",
                options: &droppen_provider::SendOptions::default(),
            },
        )
        .await
        .expect("start");
    super::wait_for("turn 1 idle", || {
        agy.run().resident(&id).is_some_and(|s| s.phase == droppen_provider::Phase::Idle)
    })
    .await;

    // Safe -> safe applies on Antigravity (ApplyNonWidening).
    stored.set(Some("plan"));
    agy.run()
        .send(
            providers.gate(),
            droppen_provider::SendTo {
                id: &id,
                text: "turn 2 safe plan",
                cwd: None,
                options: &droppen_provider::SendOptions::default(),
            },
        )
        .await
        .expect("send turn 2");
    super::wait_for("turn 2 idle", || {
        prompt_entries(&log).len() == 2
            && agy.run().resident(&id).is_some_and(|s| s.phase == droppen_provider::Phase::Idle)
    })
    .await;
    assert_eq!(prompt_entries(&log)[1], ("turn 2 safe plan".into(), "plan".into(), false));

    // Switch into turbo, then set a stale stored pick: exits turbo, clears pick, records notice.
    agy.run()
        .send(
            providers.gate(),
            droppen_provider::SendTo {
                id: &id,
                text: "turn 3 explicit turbo",
                cwd: None,
                options: &droppen_provider::SendOptions {
                    permission: Some(TURBO_PERMISSION.into()),
                    ..Default::default()
                },
            },
        )
        .await
        .expect("send turn 3");
    super::wait_for("turn 3 idle", || {
        prompt_entries(&log).len() == 3
            && agy.run().resident(&id).is_some_and(|s| s.phase == droppen_provider::Phase::Idle)
    })
    .await;
    assert!(prompt_entries(&log)[2].2);

    stored.set(Some("removed-mode"));
    agy.run()
        .send(
            providers.gate(),
            droppen_provider::SendTo {
                id: &id,
                text: "turn 4 stale from turbo",
                cwd: None,
                options: &droppen_provider::SendOptions::default(),
            },
        )
        .await
        .expect("send turn 4");
    super::wait_for("turn 4 idle", || {
        prompt_entries(&log).len() == 4
            && agy.run().resident(&id).is_some_and(|s| s.phase == droppen_provider::Phase::Idle)
    })
    .await;

    assert_eq!(prompt_entries(&log)[3], ("turn 4 stale from turbo".into(), "auto".into(), false));
    assert_eq!(
        stored.cleared(),
        vec![droppen_provider::StalePicks {
            permission: Some("removed-mode".into()),
            ..Default::default()
        }]
    );
    assert!(
        providers
            .injections()
            .host
            .session_notices(Source::Agy, &id)
            .iter()
            .any(|n| n.contains("removed-mode")),
        "expected stale permission notice"
    );
}

/// Droppen-authored Antigravity account-rotation continuations treat permission
/// as omitted even when the failed user turn carried explicit `turbo`, so a
/// tightened stored pick (`plan`) governs the continuation on the new account.
#[tokio::test]
async fn live_agy_account_rotation_continuation_honors_stored_safe_pick() {
    use droppen_accounts::store::{AccountProvider, Credential};
    use droppen_provider::{AccountChoice, SendOptions, StartAt};

    let home = tempfile::tempdir().unwrap();
    let bin = home.path().join("bin");
    let work = home.path().join("work");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    let log = home.path().join("agy-log.jsonl");

    let (_paths, accounts, providers, _alerts) = setup_providers(home.path(), Duration::from_secs(1));
    let stored = Arc::new(LiveStoredPicks::default());
    providers.injections().host.attach_picks(stored.clone());
    let acct_a = accounts
        .create("Pool A", AccountProvider::Agy, Credential::NativeLogin)
        .await
        .expect("create A");
    let acct_b = accounts
        .create("Pool B", AccountProvider::Agy, Credential::NativeLogin)
        .await
        .expect("create B");
    let agy_bin = super::install_driver_fake_agy(&bin, &log, Some(&acct_a.id));
    let _bin_guard = crate::testing::AgyBinGuard::for_home(home.path(), &agy_bin);

    let agy = providers.provider::<crate::Agy>().expect("agy");
    let work_str = work.to_string_lossy().into_owned();

    stored.set(Some(TURBO_PERMISSION));
    let session_id = agy
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: &work_str,
                text: "HOLD_TURN refactor in turbo",
                options: &SendOptions {
                    account: AccountChoice::Account(acct_a.id.clone()),
                    permission: Some(TURBO_PERMISSION.into()),
                    ..Default::default()
                },
            },
        )
        .await
        .expect("start on A in turbo");
    super::wait_for("turn 1 on A working", || prompt_entries(&log).len() == 1).await;
    assert!(prompt_entries(&log)[0].2, "turn 1 started in turbo");

    // User tightens stored pick to plan before quota rotation runs.
    stored.set(Some("plan"));
    std::fs::write(work.join("quota_out"), "1").unwrap();
    std::fs::write(work.join("quota_out_after_tool"), "1").unwrap();
    std::fs::write(work.join("release_turn"), "1").unwrap();

    super::wait_for("continuation ran on B", || {
        prompt_entries(&log).len() >= 2
            && agy.run().resident(&session_id).is_some_and(|s| s.phase == droppen_provider::Phase::Idle)
    })
    .await;

    let entries = prompt_entries(&log);
    assert!(entries[1].0.contains("refactor in turbo"), "continuation text: {}", entries[1].0);
    assert_eq!(entries[1].1, "plan", "continuation must run in stored safe mode");
    assert!(!entries[1].2, "continuation must NOT inherit turbo from failed explicit message");
    assert_eq!(
        accounts.session_account_id_for(&session_id, AccountProvider::Agy).await.as_deref(),
        Some(acct_b.id.as_str())
    );
}

/// When the user did NOT change permissions, Antigravity account-rotation
/// continuations preserve an explicit `plan` when no session pick is stored,
/// and preserve `turbo` when stored `turbo` is unchanged.
#[tokio::test]
async fn live_agy_account_rotation_preserves_unchanged_plan_and_turbo() {
    use droppen_accounts::store::{AccountProvider, Credential};
    use droppen_provider::{AccountChoice, SendOptions, StartAt};

    for (explicit_mode, stored_pick, expect_mode, expect_turbo) in [
        ("plan", None, "plan", false),
        (TURBO_PERMISSION, Some(TURBO_PERMISSION), "auto", true),
    ] {
        let home = tempfile::tempdir().unwrap();
        let bin = home.path().join("bin");
        let work = home.path().join("work");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        let log = home.path().join("agy-log.jsonl");

        let (_paths, accounts, providers, _alerts) = setup_providers(home.path(), Duration::from_secs(1));
        let stored = Arc::new(LiveStoredPicks::default());
        providers.injections().host.attach_picks(stored.clone());
        let acct_a = accounts
            .create("Pool A", AccountProvider::Agy, Credential::NativeLogin)
            .await
            .expect("create A");
        let acct_b = accounts
            .create("Pool B", AccountProvider::Agy, Credential::NativeLogin)
            .await
            .expect("create B");
        let agy_bin = super::install_driver_fake_agy(&bin, &log, Some(&acct_a.id));
        let _bin_guard = crate::testing::AgyBinGuard::for_home(home.path(), &agy_bin);

        let agy = providers.provider::<crate::Agy>().expect("agy");
        let work_str = work.to_string_lossy().into_owned();

        stored.set(stored_pick);
        let session_id = agy
            .run()
            .start(
                providers.gate(),
                StartAt {
                    cwd: &work_str,
                    text: "HOLD_TURN keep my mode",
                    options: &SendOptions {
                        account: AccountChoice::Account(acct_a.id.clone()),
                        permission: Some(explicit_mode.into()),
                        ..Default::default()
                    },
                },
            )
            .await
            .expect("start on A");
        super::wait_for("turn 1 on A working", || prompt_entries(&log).len() == 1).await;

        std::fs::write(work.join("quota_out"), "1").unwrap();
        std::fs::write(work.join("quota_out_after_tool"), "1").unwrap();
        std::fs::write(work.join("release_turn"), "1").unwrap();

        super::wait_for("continuation ran on B", || {
            prompt_entries(&log).len() >= 2
                && agy.run().resident(&session_id).is_some_and(|s| s.phase == droppen_provider::Phase::Idle)
        })
        .await;

        let entries = prompt_entries(&log);
        assert_eq!(
            entries[1].1, expect_mode,
            "case ({explicit_mode}, {stored_pick:?}) mode mismatch: {:?}",
            entries[1]
        );
        assert_eq!(
            entries[1].2, expect_turbo,
            "case ({explicit_mode}, {stored_pick:?}) turbo mismatch: {:?}",
            entries[1]
        );
        assert_eq!(
            accounts.session_account_id_for(&session_id, AccountProvider::Agy).await.as_deref(),
            Some(acct_b.id.as_str())
        );
    }
}
