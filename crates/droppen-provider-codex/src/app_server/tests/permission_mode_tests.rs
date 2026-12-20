//! The permission mode an app server runs a session in, as the row reports
//! it ([`protocol::permission_mode`], [`State::permission`]).

use super::*;

/// Every shape Codex writes a policy in, read back with every id that maps
/// to it, an id that does not, and none: the policy decides, and the id only
/// names it.
#[test]
fn every_sandbox_policy_reads_back_as_the_picker_id_it_runs() {
    let shapes = |kind: &str, thread: &str| [json!({ "type": kind }), json!({ "type": kind, "networkAccess": false }), json!(thread)];
    for policy in shapes("workspaceWrite", "workspace-write") {
        for named in [None, Some("auto"), Some("workspace-write"), Some("read-only"), Some("bypass-all")] {
            assert_eq!(
                protocol::permission_mode(&policy, named).as_deref(),
                Some("auto"),
                "{policy} named {named:?}"
            );
        }
    }
    for policy in shapes("readOnly", "read-only") {
        for named in [None, Some("read-only"), Some("auto"), Some("full-access")] {
            assert_eq!(
                protocol::permission_mode(&policy, named).as_deref(),
                Some("read-only"),
                "{policy} named {named:?}"
            );
        }
    }
    for policy in shapes("dangerFullAccess", "danger-full-access") {
        for (named, reads) in [
            (Some("full-access"), Some("full-access")),
            (Some("danger-full-access"), Some("full-access")),
            (Some("bypass-all"), Some("bypass-all")),
            // Either guess would tell a client that picked the other one its
            // pick is still waiting: no answer rather than a wrong one.
            (None, None),
            (Some("auto"), None),
        ] {
            assert_eq!(protocol::permission_mode(&policy, named).as_deref(), reads, "{policy} named {named:?}");
        }
    }
    for unknown in [Value::Null, json!({}), json!({ "type": "externalSandbox" }), json!("something-new")] {
        assert_eq!(protocol::permission_mode(&unknown, Some("auto")), None, "{unknown}");
    }
}

/// A turn started under `permission`, as the next one the harness's driver
/// runs: sent, started, acknowledged.
async fn turn_under(h: &mut Harness, permission: &str, turn: &str) {
    let options = SendOptions {
        permission: Some(permission.to_owned()),
        ..Default::default()
    };
    h.enqueue_with(permission, &options).await;
    h.driver.submit(0, false).await.unwrap();
    let start = h.request().await;
    h.event(json!({"method":"turn/started","params":{"threadId":"test-thread","turn":{"id":turn,"status":"inProgress"}}}))
        .await;
    h.event(json!({"id":start["id"],"result":{"turn":{"id":turn,"status":"inProgress"}}}))
        .await;
}

async fn turn_ends(h: &mut Harness, turn: &str) {
    h.event(json!({"method":"turn/completed","params":{"threadId":"test-thread","turn":{"id":turn,"status":"completed"}}}))
        .await;
}

/// `full-access` and `bypass-all` run one policy, so a session that picks
/// the other one is running its pick already, and is never shown a change
/// waiting to apply for it. A pick of another policy is still the next
/// turn's to bring.
#[tokio::test]
async fn full_access_and_bypass_all_never_read_as_a_change_waiting_to_apply() {
    let mut h = Harness::new().await;
    let (handle, _commands) = h.handle();
    turn_under(&mut h, "full-access", "turn-1").await;
    assert_eq!(handle.state().permission_mode.as_deref(), Some("full-access"));

    h.driver.command(Cmd::PermissionPicked("bypass-all".into())).await.unwrap();
    assert_eq!(handle.state().permission_mode.as_deref(), Some("bypass-all"), "the pick is what runs");
    turn_ends(&mut h, "turn-1").await;

    // A message sent before the pick, or by an agent, still says
    // `full-access`: the same policy, so the name the session picked stays.
    turn_under(&mut h, "full-access", "turn-2").await;
    assert_eq!(handle.state().permission_mode.as_deref(), Some("bypass-all"));

    h.driver.command(Cmd::PermissionPicked("auto".into())).await.unwrap();
    assert_eq!(
        handle.state().permission_mode.as_deref(),
        Some("bypass-all"),
        "another policy is not running until a turn brings it"
    );
    turn_ends(&mut h, "turn-2").await;
    turn_under(&mut h, "auto", "turn-3").await;
    assert_eq!(handle.state().permission_mode.as_deref(), Some("auto"));
    assert_eq!(handle.state().requested_permission_mode, None, "codex does not set requestedPermissionMode");
    assert_eq!(handle.state().scheduled, None, "codex schedules nothing this server sees");
}

/// The name survives a restart with the state it describes: it is in the
/// journal row, and a row from before it read back unchanged.
#[test]
fn the_permission_name_is_kept_in_the_journal_and_optional_in_it() {
    let named = State {
        permission: Some("bypass-all".into()),
        ..State::default()
    };
    let row = serde_json::to_value(&named).unwrap();
    assert_eq!(row["permission"], "bypass-all");
    let back: State = serde_json::from_value(row).unwrap();
    assert_eq!(back.permission.as_deref(), Some("bypass-all"));
    let unnamed = serde_json::to_value(State::default()).unwrap();
    assert!(unnamed.get("permission").is_none(), "a row with no name stays the bytes it was");
}

/// The default answer of the trait: Codex takes every setting with the next
/// turn, so there is nothing to apply and its process is left alone.
#[tokio::test]
async fn applying_settings_to_a_codex_session_is_not_needed_and_touches_nothing() {
    let mut h = Harness::new().await;
    turn_under(&mut h, "auto", "turn-1").await;
    let providers = h.providers.clone();
    assert_eq!(
        providers.apply_settings(Source::Codex, "test-thread").await,
        droppen_provider::ApplyOutcome::NotNeeded
    );
    h.writes_nothing().await;
    assert_eq!(h.driver.state.active.as_deref(), Some("turn-1"), "the turn runs on");
}
