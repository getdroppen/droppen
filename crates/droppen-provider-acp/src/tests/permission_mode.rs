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
