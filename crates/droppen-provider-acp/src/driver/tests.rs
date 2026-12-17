use super::*;
use crate::protocol::{category, option_for};

#[test]
fn current_mode_updates_and_config_options_stay_in_sync() {
    let answer = serde_json::json!({
        "configOptions": [
            {"id": "mode", "name": "Mode", "category": "mode", "type": "select", "currentValue": "plan",
             "options": [{"value": "default", "name": "Default"}, {"value": "plan", "name": "Plan"}]}
        ],
        "modes": {
            "currentModeId": "plan",
            "availableModes": [{"id": "default", "name": "Default"}, {"id": "plan", "name": "Plan"}]
        }
    });
    let mut state = State::opened(
        crate::protocol::config_options(&answer),
        crate::protocol::session_modes(&answer),
        None,
    );
    state.current_mode_changed("default");
    assert_eq!(state.modes.as_ref().map(|m| m.current_mode_id.as_str()), Some("default"));
    assert_eq!(
        option_for(&state.options, category::MODE).and_then(|o| o.current_value.as_deref()),
        Some("default")
    );

    state.options = crate::protocol::config_options(&serde_json::json!({
        "configOptions": [
            {"id": "mode", "name": "Mode", "category": "mode", "type": "select", "currentValue": "plan",
             "options": [{"value": "default", "name": "Default"}, {"value": "plan", "name": "Plan"}]}
        ]
    }));
    state.sync_modes_from_options();
    assert_eq!(state.modes.as_ref().map(|m| m.current_mode_id.as_str()), Some("plan"));
}
