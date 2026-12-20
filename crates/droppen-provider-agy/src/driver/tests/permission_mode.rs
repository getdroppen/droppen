//! The permission mode agy runs a session in, as the row reports it: Turbo
//! when the session was started with it, else the mode agy published.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use droppen_acp::protocol::{session_modes, ConfigOption};
use droppen_provider::models::TURBO_PERMISSION;
use droppen_provider::ApplyOutcome;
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
