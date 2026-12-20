//! `system:status` permission mode updates and `requestedPermissionMode` reporting.

use super::*;

#[derive(Default)]
struct CountingFeeds(Mutex<Vec<String>>);

impl CountingFeeds {
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.0.lock().expect("feeds poisoned"))
    }
}

impl droppen_provider::SessionFeeds for CountingFeeds {
    fn poke(&self, key: &str) {
        self.0.lock().expect("feeds poisoned").push(key.to_string());
    }
}

struct NullRefresh;

impl droppen_http::refresh::RefreshSink for NullRefresh {
    fn request_refresh(&self, _expected: Option<(&dyn std::fmt::Display, &str)>) {}
    fn publish(&self, _frame: String) {}
}

/// `system:status` with a non-blank `permissionMode` classifies as
/// [`Event::PermissionMode`] with the same trimming and blank-filtering as
/// `system:init`; extra fields such as `written_at` are ignored, and status
/// lines without a non-blank `permissionMode` remain [`Event::Housekeeping`].
#[test]
fn system_status_classifies_permission_mode_and_leaves_other_status_as_housekeeping() {
    assert_eq!(
        classify(r#"{"type":"system","subtype":"status","status":null,"permissionMode":"default","session_id":"s1","uuid":"u1"}"#),
        Event::PermissionMode { mode: "default".into() },
        "plain status carrying permissionMode"
    );
    assert_eq!(
        classify(
            r#"{"type":"system","subtype":"status","status":null,"permissionMode":"plan","session_id":"s1","uuid":"u2","written_at":"2026-12-20T01:55:00.000Z","extra":true}"#
        ),
        Event::PermissionMode { mode: "plan".into() },
        "status with extra fields including written_at"
    );
    assert_eq!(
        classify(r#"{"type":"system","subtype":"status","permissionMode":"  acceptEdits  "}"#),
        Event::PermissionMode {
            mode: "acceptEdits".into()
        },
        "trimmed like system:init"
    );
    for housekeeping in [
        r#"{"type":"system","subtype":"status","status":"compacting"}"#,
        r#"{"type":"system","subtype":"status","status":null,"written_at":"2026-12-20T01:55:00.000Z"}"#,
        r#"{"type":"system","subtype":"status","permissionMode":null}"#,
        r#"{"type":"system","subtype":"status","permissionMode":""}"#,
        r#"{"type":"system","subtype":"status","permissionMode":"   "}"#,
        r#"{"type":"system","subtype":"status","permissionMode":42}"#,
    ] {
        assert_eq!(classify(housekeeping), Event::Housekeeping, "housekeeping: {housekeeping}");
    }
}

/// Cold start with `--permission-mode auto` on a model that does not support
/// `auto`: `system:init` writes `auto`, and a later `system:status` downgrades
/// it to `default`. The published row reports `permissionMode: "default"` and
/// `requestedPermissionMode: "auto"`, and pokes the session feed.
#[tokio::test]
async fn cold_start_downgrade_publishes_running_default_and_requested_auto() {
    let handshake = format!(
        r#"printf '%s\n' '{{"type":"system","subtype":"init","session_id":"{SESSION}","permissionMode":"auto"}}'"#
    );
    let body = r#"
await_file downgrade
printf '%s\n' '{"type":"system","subtype":"status","status":null,"permissionMode":"default","written_at":"2026-12-20T01:55:00.000Z"}'
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$LOG"
done
"#;
    let harness = Harness::build(
        &handshake,
        body,
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            live: Some(Fingerprint {
                permission: Some("auto".to_string()),
                ..Fingerprint::default()
            }),
            ..Adoption::default()
        },
    )
    .await;
    let feeds = Arc::new(CountingFeeds::default());
    harness
        .registry
        .host
        .attach_listeners(feeds.clone(), droppen_http::refresh::Refresh::new(Arc::new(NullRefresh)));

    until("the init", || harness.state().phase == Phase::Idle).await;
    assert_eq!(harness.state().permission_mode.as_deref(), Some("auto"));
    assert_eq!(harness.state().requested_permission_mode.as_deref(), Some("auto"));
    feeds.take();

    harness.nudge("downgrade");
    until("the status downgrade to publish", || {
        harness.state().permission_mode.as_deref() == Some("default")
    })
    .await;

    let state = harness.state();
    assert_eq!(state.permission_mode.as_deref(), Some("default"));
    assert_eq!(state.requested_permission_mode.as_deref(), Some("auto"));
    let info: droppen_sessions::ResidentInfo = state.into();
    assert_eq!(info.permission_mode.as_deref(), Some("default"));
    assert_eq!(info.requested_permission_mode.as_deref(), Some("auto"));
    let wire = serde_json::to_value(&info).expect("serialize ResidentInfo");
    assert_eq!(wire["permissionMode"], "default");
    assert_eq!(wire["requestedPermissionMode"], "auto");
    assert!(
        !feeds.take().is_empty(),
        "a permission mode change from system:status pokes the session feed"
    );
}

/// A `system:status` repeating the permission mode already reported by
/// `system:init` must not republish or poke the session feed.
#[tokio::test]
async fn status_matching_init_does_not_republish_or_poke_feed() {
    let handshake = format!(
        r#"printf '%s\n' '{{"type":"system","subtype":"init","session_id":"{SESSION}","permissionMode":"auto"}}'"#
    );
    let body = r#"
await_file same
printf '%s\n' '{"type":"system","subtype":"status","status":null,"permissionMode":"auto","written_at":"2026-12-20T01:55:00.000Z"}'
await_file change
printf '%s\n' '{"type":"system","subtype":"status","status":null,"permissionMode":"default","written_at":"2026-12-20T01:55:02.000Z"}'
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$LOG"
done
"#;
    let harness = Harness::build(
        &handshake,
        body,
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            live: Some(Fingerprint {
                permission: Some("auto".to_string()),
                ..Fingerprint::default()
            }),
            ..Adoption::default()
        },
    )
    .await;
    let feeds = Arc::new(CountingFeeds::default());
    harness
        .registry
        .host
        .attach_listeners(feeds.clone(), droppen_http::refresh::Refresh::new(Arc::new(NullRefresh)));

    until("the init", || harness.state().phase == Phase::Idle).await;
    assert_eq!(harness.state().permission_mode.as_deref(), Some("auto"));
    feeds.take();

    // Plant a sentinel on the mirror and mark `stalled = true`. `on_line`
    // always clears `stalled` via `touch()`, so `!stalled` proves the driver
    // processed the status line; keeping the sentinel proves `publish()` did
    // not run for a matching mode.
    {
        let mut shared = harness.shared.lock().expect("mirror");
        shared.stalled = true;
        shared.permission_mode = Some("sentinel".to_string());
    }
    harness.nudge("same");
    until("the matching status line to be processed", || !harness.state().stalled).await;
    assert_eq!(
        harness.state().permission_mode.as_deref(),
        Some("sentinel"),
        "a status line matching init must not republish"
    );
    assert!(feeds.take().is_empty(), "a status line matching init must not poke the feed");

    // Positive control: a status line that changes the mode does republish and poke.
    harness.nudge("change");
    until("the changed status line to publish", || {
        harness.state().permission_mode.as_deref() == Some("default")
    })
    .await;
    assert!(!feeds.take().is_empty(), "a status line changing the mode pokes the feed");
}

/// Replay reconstructs the last `system:status` permission mode and never
/// treats a trailing status line as an open turn.
#[tokio::test]
async fn replay_applies_status_permission_mode_without_opening_ghost_turn() {
    let history = format!(
        r#"
printf '%s\n' '{{"type":"system","subtype":"init","session_id":"{SESSION}","permissionMode":"auto"}}'
printf '%s\n' '{{"type":"result","subtype":"success","is_error":false}}'
printf '%s\n' '{{"type":"system","subtype":"status","status":null,"permissionMode":"default","written_at":"2026-12-20T01:55:00.000Z"}}'
"#
    );
    let harness = Harness::build(
        &history,
        "while IFS= read -r line; do printf '%s\\n' \"$line\" >> \"$LOG\"; done\n",
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_millis(120),
        NEVER_SETTLES,
        Adoption {
            attach: Some(Witness::None),
            live: Some(Fingerprint {
                permission: Some("auto".to_string()),
                ..Fingerprint::default()
            }),
            ..Adoption::default()
        },
    )
    .await;

    until("the replay to settle idle", || harness.state().phase == Phase::Idle).await;
    assert_eq!(harness.state().permission_mode.as_deref(), Some("default"));
    assert_eq!(harness.state().requested_permission_mode.as_deref(), Some("auto"));
}

/// `requestedPermissionMode` names the process's `--permission-mode` (or
/// `default` when launched without one), is absent for instant chats, and is
/// absent for adopted pre-upgrade processes whose fingerprint is unknown.
#[tokio::test]
async fn requested_permission_mode_covers_launch_flag_default_chat_and_unknown_live() {
    for mode in ["acceptEdits", "auto", "plan", "dontAsk", "bypassPermissions"] {
        let fp = Fingerprint {
            permission: Some(mode.to_string()),
            ..Fingerprint::default()
        };
        assert_eq!(fp.requested_permission().as_deref(), Some(mode));
    }
    assert_eq!(
        Fingerprint::default().requested_permission().as_deref(),
        Some("default"),
        "a process started without --permission-mode requested the CLI default"
    );
    let chat = Fingerprint {
        chat: true,
        permission: Some("auto".to_string()),
        ..Fingerprint::default()
    };
    assert_eq!(chat.requested_permission(), None, "an instant chat has no requested mode");

    // Pre-upgrade adopted process with `live: None` has unknown launch flags.
    let handshake = format!(
        r#"printf '%s\n' '{{"type":"system","subtype":"init","session_id":"{SESSION}","permissionMode":"default"}}'"#
    );
    let harness = Harness::build(
        &handshake,
        "while IFS= read -r line; do printf '%s\\n' \"$line\" >> \"$LOG\"; done\n",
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
    assert_eq!(harness.state().permission_mode.as_deref(), Some("default"));
    assert_eq!(harness.state().requested_permission_mode, None);
}
