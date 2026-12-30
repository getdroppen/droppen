//! Live permission-pick enforcement for permission-less messages and steering
//! on a running Claude Code resident.

use super::permission_switch_tests::{in_mode, init, switch_harness, switching, ANSWERS};
use super::*;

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

fn open_recipe(harness: &Harness) -> Recipe {
    harness.recipe(Fingerprint::default())
}

fn release_go(harness: &Harness) {
    std::fs::write(&harness.go, "").expect("touch go");
}

/// Between-turns change from `bypassPermissions` to `plan`: in-place switch is
/// refused (`BypassToPlan`), so the next permission-less message restarts the
/// resident under `--permission-mode plan`.
#[tokio::test]
async fn live_claude_between_turns_bypass_to_plan_restarts_for_permissionless_message() {
    let harness = switch_harness(
        &init(Some("2.1.353"), "bypassPermissions"),
        &switching(ANSWERS),
        Adoption {
            live: Some(in_mode(Some("bypassPermissions"))),
            ..Adoption::default()
        },
    )
    .await;
    let stored = Arc::new(LiveStoredPicks::default());
    harness.injections.host.attach_picks(stored.clone());

    stored.set(Some("plan"));
    harness.send_with("turn 2 without permission", open_recipe(&harness));

    until("respawned into plan", || {
        harness.spawns().iter().any(|argv| argv.contains("--permission-mode plan"))
            && harness.after().iter().any(|line| line.contains("turn 2 without permission"))
    })
    .await;
    assert!(
        harness.seen().iter().all(|line| !line.contains("turn 2 without permission")),
        "permission-less turn 2 must NOT run on the old bypassPermissions process"
    );
}

/// Mid-turn change from `bypassPermissions` to `plan` followed by a
/// permission-less send: the message queues behind turn 1, and when turn 1
/// ends the resident restarts under `--permission-mode plan`.
#[tokio::test]
async fn live_claude_mid_turn_bypass_to_plan_restarts_for_permissionless_message() {
    let harness = switch_harness(
        &init(Some("2.1.353"), "bypassPermissions"),
        hold_until_released(),
        Adoption {
            live: Some(in_mode(Some("bypassPermissions"))),
            ..Adoption::default()
        },
    )
    .await;
    let stored = Arc::new(LiveStoredPicks::default());
    harness.injections.host.attach_picks(stored.clone());
    stored.set(Some("bypassPermissions"));

    harness.send_with("turn 1 in bypass", open_recipe(&harness));
    until("turn 1 running", || harness.seen().iter().any(|line| line.contains("turn 1 in bypass"))).await;

    // User changes permission to plan mid-turn, then permission-less message arrives.
    stored.set(Some("plan"));
    harness.send_with("turn 2 after mid-turn change", open_recipe(&harness));
    until("turn 2 queued", || harness.queued().len() == 1).await;

    release_go(&harness);
    until("respawned in plan for turn 2", || {
        harness.spawns().iter().any(|argv| argv.contains("--permission-mode plan"))
            && harness
                .after()
                .iter()
                .any(|line| line.contains("turn 2 after mid-turn change"))
    })
    .await;
    assert!(
        harness.seen().iter().all(|line| !line.contains("turn 2 after mid-turn change")),
        "turn 2 must not run on the old bypassPermissions process"
    );
}

/// A permission-less message queued while stored pick is still
/// `bypassPermissions` picks up a subsequent change to `plan` and restarts
/// under `--permission-mode plan` when turn 1 finishes.
#[tokio::test]
async fn live_claude_queued_permissionless_message_restarts_after_later_pick_change() {
    let harness = switch_harness(
        &init(Some("2.1.353"), "bypassPermissions"),
        hold_until_released(),
        Adoption {
            live: Some(in_mode(Some("bypassPermissions"))),
            ..Adoption::default()
        },
    )
    .await;
    let stored = Arc::new(LiveStoredPicks::default());
    harness.injections.host.attach_picks(stored.clone());
    stored.set(Some("bypassPermissions"));

    harness.send_with("turn 1 in bypass", open_recipe(&harness));
    until("turn 1 running", || harness.seen().iter().any(|line| line.contains("turn 1 in bypass"))).await;

    // Queue permission-less message BEFORE stored pick changes.
    harness.send_with("queued before pick change", open_recipe(&harness));
    until("turn 2 queued", || harness.queued().len() == 1).await;

    // User switches stored pick to plan while turn 2 is waiting in the queue.
    stored.set(Some("plan"));
    release_go(&harness);

    until("respawned in plan for queued turn 2", || {
        harness.spawns().iter().any(|argv| argv.contains("--permission-mode plan"))
            && harness
                .after()
                .iter()
                .any(|line| line.contains("queued before pick change"))
    })
    .await;
    assert!(
        harness.seen().iter().all(|line| !line.contains("queued before pick change")),
        "queued message must not run on the old bypassPermissions process"
    );
}

/// Steering a permission-less message into an in-flight `bypassPermissions`
/// turn after stored pick changed to `plan` returns `NeedsRestart` (kept
/// queued, never written to the dangerous process's stdin), then restarts into
/// `plan` once turn 1 finishes.
#[tokio::test]
async fn live_claude_steer_refused_into_dangerous_turn_when_stored_pick_is_safe() {
    let harness = switch_harness(
        &init(Some("2.1.353"), "bypassPermissions"),
        hold_until_released(),
        Adoption {
            live: Some(in_mode(Some("bypassPermissions"))),
            ..Adoption::default()
        },
    )
    .await;
    let stored = Arc::new(LiveStoredPicks::default());
    harness.injections.host.attach_picks(stored.clone());
    stored.set(Some("bypassPermissions"));

    harness.send_with("turn 1 in bypass", open_recipe(&harness));
    until("turn 1 running", || harness.seen().iter().any(|line| line.contains("turn 1 in bypass"))).await;

    stored.set(Some("plan"));
    harness.send_with("steer attempt", open_recipe(&harness));
    until("steer message queued", || harness.queued().len() == 1).await;
    let qid = harness.qid("steer attempt");

    let outcome = harness.steer(&qid).await;
    assert!(
        matches!(outcome, QueueOutcome::NeedsRestart { .. }),
        "steer into dangerous turn with safe stored pick must require restart, got {outcome:?}"
    );
    assert!(
        harness.seen().iter().all(|line| !line.contains("steer attempt")),
        "steered message must NOT be written into the dangerous turn's stdin"
    );

    release_go(&harness);
    until("respawned in plan for queued steer message", || {
        harness.spawns().iter().any(|argv| argv.contains("--permission-mode plan"))
            && harness.after().iter().any(|line| line.contains("steer attempt"))
    })
    .await;
}

/// Storing a dangerous mode (`bypassPermissions`) while the live Claude
/// resident runs in a safe mode (`auto`) must NOT widen or respawn the process
/// for a permission-less message.
#[tokio::test]
async fn live_claude_stored_dangerous_never_widens_safe_process() {
    let harness = switch_harness(
        &init(Some("2.1.353"), "auto"),
        &switching(ANSWERS),
        Adoption {
            live: Some(in_mode(Some("auto"))),
            ..Adoption::default()
        },
    )
    .await;
    let stored = Arc::new(LiveStoredPicks::default());
    harness.injections.host.attach_picks(stored.clone());

    stored.set(Some("bypassPermissions"));
    harness.send_with("must stay in auto", open_recipe(&harness));

    until("delivered on original safe process", || {
        harness.seen().iter().any(|line| line.contains("must stay in auto"))
    })
    .await;
    assert!(harness.spawns().is_empty(), "must not respawn to widen safe process");
    assert_eq!(harness.state().permission_mode.as_deref(), Some("auto"));
}

/// Without a stored pick, a permission-less message keeps the running mode
/// unchanged; an explicit permission on the message still switches/restarts
/// even when widening from `auto` to `bypassPermissions`.
#[tokio::test]
async fn live_claude_no_stored_pick_and_explicit_permission_unchanged() {
    let harness = switch_harness(
        &init(Some("2.1.353"), "auto"),
        &switching(ANSWERS),
        Adoption {
            live: Some(in_mode(Some("auto"))),
            ..Adoption::default()
        },
    )
    .await;
    let stored = Arc::new(LiveStoredPicks::default());
    harness.injections.host.attach_picks(stored.clone());

    // No stored pick -> runs on the live process unchanged.
    harness.send_with("no pick message", open_recipe(&harness));
    until("no-pick message delivered", || {
        harness.seen().iter().any(|line| line.contains("no pick message"))
    })
    .await;
    assert!(harness.spawns().is_empty());

    // Explicit permission -> still restarts into bypassPermissions even though stored is plan.
    stored.set(Some("plan"));
    let explicit_recipe = crate::resident::spawn::with_permission_mode(&open_recipe(&harness), "bypassPermissions");
    harness.send_with("explicit bypass message", explicit_recipe);
    until("respawned into explicit bypassPermissions", || {
        harness
            .spawns()
            .iter()
            .any(|argv| argv.contains("--permission-mode bypassPermissions"))
            && harness.after().iter().any(|line| line.contains("explicit bypass message"))
    })
    .await;
}
