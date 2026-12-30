//! Live permission-pick enforcement for permission-less messages and steering
//! on a running Claude Code resident.

use super::permission_switch_tests::{in_mode, init, switch_harness, switching, ANSWERS, INIT_MODEL};
use super::rotation_tests::{accounts_in, refused_once, rotated_claude, SESSION_LIMIT, TURN_OK};
use super::*;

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

/// Safe-to-safe stored picks (e.g. CLI switched to `acceptEdits` via "always
/// allow" while stored pick is `default` or `plan`) must NOT restart Claude on
/// permission-less messages.
#[tokio::test]
async fn live_claude_safe_to_safe_keeps_live_without_restart() {
    let harness = switch_harness(
        &init(Some("2.1.353"), "acceptEdits"),
        &switching(ANSWERS),
        Adoption {
            live: Some(in_mode(Some("default"))),
            ..Adoption::default()
        },
    )
    .await;
    let stored = Arc::new(LiveStoredPicks::default());
    harness.injections.host.attach_picks(stored.clone());

    stored.set(Some("plan"));
    harness.send_with("safe to safe no restart", open_recipe(&harness));
    until("delivered on original safe process", || {
        harness.seen().iter().any(|line| line.contains("safe to safe no restart"))
    })
    .await;
    assert!(harness.spawns().is_empty(), "safe-to-safe must not restart Claude");
}

/// When the running Claude process's permission mode is unknown (`None`), a
/// stored safe pick still tightens it.
#[tokio::test]
async fn live_claude_unknown_live_mode_tightens_to_stored_safe_pick() {
    let unknown_init = format!(
        r#"printf '%s\n' '{{"type":"system","subtype":"init","session_id":"{SESSION}","model":"{INIT_MODEL}","claude_code_version":"2.1.353"}}'"#
    );
    let harness = Harness::build(
        &unknown_init,
        &switching(ANSWERS),
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            live: None,
            ..Adoption::default()
        },
    )
    .await;
    until("the init", || harness.state().phase == Phase::Idle).await;
    let stored = Arc::new(LiveStoredPicks::default());
    harness.injections.host.attach_picks(stored.clone());

    stored.set(Some("plan"));
    harness.send_with("tighten unknown live", open_recipe(&harness));
    until("respawned into plan from unknown live mode", || {
        harness.spawns().iter().any(|argv| argv.contains("--permission-mode plan"))
            && harness.after().iter().any(|line| line.contains("tighten unknown live"))
    })
    .await;
}

/// An unrecognized stored Claude permission mode while the live process is in
/// `bypassPermissions` refuses and dequeues every permission-less message
/// without spawning the invalid mode and without clearing the stored pick,
/// while an explicit safe mode still restarts and runs.
#[tokio::test]
async fn live_claude_stale_stored_permission_refuses_without_clearing_while_dangerous() {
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

    // Start turn 1 in bypassPermissions so we can also test steer refusal.
    harness.send_with("turn 1 in bypass", open_recipe(&harness));
    until("turn 1 running", || harness.seen().iter().any(|line| line.contains("turn 1 in bypass"))).await;

    stored.set(Some("removed-mode"));
    harness.send_with("refused 1", open_recipe(&harness));
    harness.send_with("refused 2", open_recipe(&harness));
    let explicit_plan = crate::resident::spawn::with_permission_mode(&open_recipe(&harness), "plan");
    harness.send_with("explicit plan runs", explicit_plan);
    until("3 queued", || harness.queued().len() == 3).await;

    let qid1 = harness.qid("refused 1");
    let steer_outcome = harness.steer(&qid1).await;
    assert!(
        matches!(steer_outcome, QueueOutcome::Refused { .. }),
        "steer with stale stored pick on dangerous live process must be refused, got {steer_outcome:?}"
    );

    release_go(&harness);
    until("explicit plan respawned and ran", || {
        harness.spawns().iter().any(|argv| argv.contains("--permission-mode plan"))
            && harness.after().iter().any(|line| line.contains("explicit plan runs"))
    })
    .await;

    assert!(
        harness.spawns().iter().all(|argv| !argv.contains("removed-mode")),
        "must never spawn with unrecognized stored permission: {:?}",
        harness.spawns()
    );
    assert!(
        harness.seen().iter().all(|line| !line.contains("refused 1") && !line.contains("refused 2")),
        "refused permission-less messages must not run on bypassPermissions process"
    );
    assert!(
        harness.after().iter().all(|line| !line.contains("refused 1") && !line.contains("refused 2")),
        "refused messages must be removed from queue and not re-run later"
    );
    assert!(stored.cleared().is_empty(), "stored stale pick must NOT be cleared while dangerous");
    assert_eq!(
        droppen_provider::PermissionPicks::stored_permission(stored.as_ref(), Source::Claude, SESSION).as_deref(),
        Some("removed-mode")
    );
    assert!(
        harness
            .injections
            .host
            .session_notices(Source::Claude, SESSION)
            .iter()
            .any(|n| n.contains("removed-mode")),
        "expected stale permission notice"
    );
}

/// Droppen-authored Claude continuations (both account switch and quota-hold
/// lift) treat permission as omitted, so tightening the stored pick from
/// `bypassPermissions` to `plan` runs the continuation in `plan`.
#[tokio::test]
async fn live_claude_account_switch_and_hold_lift_continuations_honor_stored_safe_pick() {
    // Part 1: Account switch (Wait::Now) while running in bypassPermissions.
    {
        let home = tempfile::tempdir().expect("tempdir");
        let (_, bare) = accounts_in(home.path(), &[("a@work", true), ("b@team", true)], None).await;
        let live = Fingerprint {
            permission: Some("bypassPermissions".into()),
            ..bare.clone()
        };
        let resets = rest::now_ms() / 1000 + 7200;
        let harness = Harness::build_in(
            home,
            &preamble(),
            &refused_once("five_hour", resets, SESSION_LIMIT, ""),
            Duration::from_secs(3600),
            Duration::from_secs(3600),
            Duration::from_millis(120),
            NEVER_SETTLES,
            Adoption {
                live: Some(live.clone()),
                recipe: Some(live.clone()),
                recipe_args: vec!["--permission-mode".to_owned(), "bypassPermissions".to_owned()],
                ..Adoption::default()
            },
        )
        .await;
        harness.plan_claude(&rotated_claude(TURN_OK));
        let stored = Arc::new(LiveStoredPicks::default());
        harness.injections.host.attach_picks(stored.clone());
        stored.set(Some("bypassPermissions"));

        until("init idle", || harness.state().phase == Phase::Idle).await;
        // Original user message carried explicit bypassPermissions (like the web composer).
        harness.send_with("work in bypass", harness.recipe(live.clone()));
        until("turn working", || harness.state().phase == Phase::Working).await;

        stored.set(Some("plan"));
        harness.release();

        until("continuation ran on b@team", || {
            harness.after().len() == 1 && harness.state().phase == Phase::Idle
        })
        .await;
        let respawns = harness.respawns();
        assert_eq!(respawns.len(), 1, "expected one account-switch respawn: {respawns:?}");
        assert!(
            respawns[0].contains("--permission-mode plan"),
            "account-switch continuation must spawn in stored plan mode: {}",
            respawns[0]
        );
        assert!(
            !respawns[0].contains("bypassPermissions"),
            "account-switch continuation must NOT inherit bypassPermissions: {}",
            respawns[0]
        );
    }

    // Part 2: Hold lift (quota recovery) while running in bypassPermissions.
    {
        let home = tempfile::tempdir().expect("tempdir");
        let (_, bare) = accounts_in(home.path(), &[("a@work", true), ("relay", false)], None).await;
        let live = Fingerprint {
            permission: Some("bypassPermissions".into()),
            ..bare.clone()
        };
        let resets = rest::now_ms() / 1000 + 2;
        let result = format!(
            r#"{{"type":"result","subtype":"success","is_error":true,"result":"Claude AI usage limit reached|{resets}","api_error_status":429}}"#
        );
        let harness = Harness::rotating_with(
            home,
            &refused_once("five_hour", resets, &result, ""),
            live.clone(),
            Duration::from_millis(50),
            Vec::new(),
            None,
        )
        .await;
        harness.plan_claude(&rotated_claude(TURN_OK));
        let stored = Arc::new(LiveStoredPicks::default());
        harness.injections.host.attach_picks(stored.clone());
        stored.set(Some("bypassPermissions"));

        until("init idle", || harness.state().phase == Phase::Idle).await;
        harness.send_with("first in bypass", harness.recipe(live.clone()));
        until("turn working", || harness.state().phase == Phase::Working).await;
        harness.release();
        until("held on quota", || harness.rotations().len() == 1).await;

        // User tightens permission while waiting for quota recovery.
        stored.set(Some("plan"));

        until("hold-lift continuation respawned in plan", || {
            harness.after().len() == 1 && harness.state().phase == Phase::Idle
        })
        .await;
        let respawns = harness.respawns();
        assert!(
            respawns.iter().any(|argv| argv.contains("--permission-mode plan")),
            "hold-lift continuation must respawn in plan: {respawns:?}"
        );
        assert!(
            harness.seen().len() == 1,
            "hold-lift continuation must NOT run on the old bypassPermissions process: {:?}",
            harness.seen()
        );
    }
}

/// When the user did NOT change permissions, Claude account-switch
/// continuations preserve the original `--permission-mode` across
/// `bypassPermissions`, `plan`, `acceptEdits`, and an explicit `plan` with no
/// stored pick (matching `main`).
#[tokio::test]
async fn live_claude_account_switch_preserves_unchanged_permission_mode() {
    let cases = [
        ("bypassPermissions", Some("bypassPermissions")),
        ("plan", Some("plan")),
        ("acceptEdits", Some("acceptEdits")),
        ("plan", None),
    ];
    for (mode, stored_pick) in cases {
        let home = tempfile::tempdir().expect("tempdir");
        let (_, bare) = accounts_in(home.path(), &[("a@work", true), ("b@team", true)], None).await;
        let live = Fingerprint {
            permission: Some(mode.into()),
            ..bare.clone()
        };
        let resets = rest::now_ms() / 1000 + 7200;
        let harness = Harness::build_in(
            home,
            &preamble(),
            &refused_once("five_hour", resets, SESSION_LIMIT, ""),
            Duration::from_secs(3600),
            Duration::from_secs(3600),
            Duration::from_millis(120),
            NEVER_SETTLES,
            Adoption {
                live: Some(live.clone()),
                recipe: Some(live.clone()),
                recipe_args: vec!["--permission-mode".to_owned(), mode.to_owned()],
                ..Adoption::default()
            },
        )
        .await;
        harness.plan_claude(&rotated_claude(TURN_OK));
        let stored = Arc::new(LiveStoredPicks::default());
        harness.injections.host.attach_picks(stored.clone());
        stored.set(stored_pick);

        until("init idle", || harness.state().phase == Phase::Idle).await;
        let recipe = crate::resident::spawn::with_permission_mode(&harness.recipe(bare.clone()), mode);
        harness.send_with("work on A", recipe);
        until("turn working", || harness.state().phase == Phase::Working).await;
        harness.release();

        until("continuation ran on b@team", || {
            harness.after().len() == 1 && harness.state().phase == Phase::Idle
        })
        .await;
        let respawns = harness.respawns();
        assert_eq!(respawns.len(), 1, "case ({mode}, {stored_pick:?}): {respawns:?}");
        let expected_flag = format!("--permission-mode {mode}");
        assert!(
            respawns[0].contains(&expected_flag),
            "case ({mode}, {stored_pick:?}) must preserve {expected_flag}: {}",
            respawns[0]
        );
        assert_eq!(
            harness.recorded_fingerprint().and_then(|fp| fp.permission).as_deref(),
            Some(mode),
            "case ({mode}, {stored_pick:?}) recorded fingerprint permission"
        );
    }
}

/// When the user did NOT change permissions, Claude quota hold-lift
/// continuations preserve the original permission mode across
/// `bypassPermissions`, `plan`, `acceptEdits`, and an explicit `plan` with no
/// stored pick (matching `main`, with no unintended restart or mode loss).
#[tokio::test]
async fn live_claude_hold_lift_preserves_unchanged_permission_mode() {
    let cases = [
        ("bypassPermissions", Some("bypassPermissions")),
        ("plan", Some("plan")),
        ("acceptEdits", Some("acceptEdits")),
        ("plan", None),
    ];
    for (mode, stored_pick) in cases {
        let home = tempfile::tempdir().expect("tempdir");
        let (_, bare) = accounts_in(home.path(), &[("a@work", true), ("relay", false)], None).await;
        let live = Fingerprint {
            permission: Some(mode.into()),
            ..bare.clone()
        };
        let resets = rest::now_ms() / 1000 + 2;
        let result = format!(
            r#"{{"type":"result","subtype":"success","is_error":true,"result":"Claude AI usage limit reached|{resets}","api_error_status":429}}"#
        );
        let harness = Harness::rotating_with(
            home,
            &refused_once("five_hour", resets, &result, ""),
            live.clone(),
            Duration::from_millis(50),
            Vec::new(),
            None,
        )
        .await;
        let stored = Arc::new(LiveStoredPicks::default());
        harness.injections.host.attach_picks(stored.clone());
        stored.set(stored_pick);

        until("init idle", || harness.state().phase == Phase::Idle).await;
        harness.send_with("first on A", harness.recipe(live.clone()));
        until("turn working", || harness.state().phase == Phase::Working).await;
        harness.release();
        until("held on quota", || harness.rotations().len() == 1).await;

        until("hold-lift continuation ran on original process", || harness.seen().len() == 2).await;
        harness.release();
        until("continuation finished", || harness.state().phase == Phase::Idle).await;

        assert!(
            harness.spawns().is_empty(),
            "case ({mode}, {stored_pick:?}) must stay on original process without respawn: {:?}",
            harness.spawns()
        );
        assert_eq!(
            harness.recorded_fingerprint().and_then(|fp| fp.permission).as_deref(),
            Some(mode),
            "case ({mode}, {stored_pick:?}) must keep permission mode {mode}"
        );
    }
}
