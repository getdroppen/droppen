use super::*;
use serde_json::json;

#[test]
fn a_plugin_pane_keeps_its_ids_and_a_small_flat_state() {
    let content = json!({
        "kind": "plugin", "plugin": "tasks", "pane": "checklist",
        "state": { "group": "inbox", "limit": 20, "done": false, "since": null },
    });
    assert_eq!(PaneContent::sanitize(Some(&content)).to_value(), content);
    let mut extra = content.clone();
    extra["unknown"] = json!("dropped");
    assert_eq!(
        PaneContent::sanitize(Some(&extra)).to_value(),
        content,
        "unknown fields go, the pane stays"
    );
    let mut on_other = content.clone();
    on_other["machine"] = json!("elsewhere");
    assert_eq!(
        PaneContent::sanitize(Some(&on_other)).to_value(),
        on_other,
        "plugin panes keep their device"
    );
    let bare = json!({ "kind": "plugin", "plugin": "tasks", "pane": "c" });
    assert_eq!(PaneContent::sanitize(Some(&bare)).to_value(), bare);
    let layout = json!({ "type": "leaf", "id": "plugin-1", "content": content });
    assert_eq!((Some(&layout)).sanitize_node(&mut 6), layout);
}

#[test]
fn a_state_that_is_nested_or_too_big_is_dropped_and_the_pane_kept() {
    let bare = json!({ "kind": "plugin", "plugin": "tasks", "pane": "checklist" });
    for state in [
        json!({ "nested": { "a": 1 } }),
        json!({ "list": [1, 2] }),
        json!("not an object"),
        json!({ "big": "x".repeat(PLUGIN_PANE_STATE_BYTES) }),
    ] {
        let mut content = bare.clone();
        content["state"] = state;
        assert_eq!(PaneContent::sanitize(Some(&content)).to_value(), bare);
    }
    let mut fits = bare.clone();
    fits["state"] = json!({ "s": "x".repeat(PLUGIN_PANE_STATE_BYTES - 8) });
    assert_eq!(serde_json::to_string(&fits["state"]).unwrap().len(), PLUGIN_PANE_STATE_BYTES);
    assert_eq!(PaneContent::sanitize(Some(&fits)).to_value(), fits, "exactly the limit is within it");
}

#[test]
fn a_plugin_pane_with_bad_ids_is_an_empty_slot() {
    for (plugin, pane) in [
        (json!("Tasks"), json!("checklist")),
        (json!("../x"), json!("checklist")),
        (json!(null), json!("checklist")),
        (json!("tasks"), json!("Checklist")),
        (json!("tasks"), json!("1pane")),
        (json!("tasks"), json!("")),
        (json!("tasks"), json!("x".repeat(33))),
        (json!("tasks"), json!(7)),
    ] {
        let content = json!({ "kind": "plugin", "plugin": plugin, "pane": pane });
        assert_eq!(PaneContent::sanitize(Some(&content)).to_value(), picker(), "{content}");
    }
}

#[test]
fn the_legacy_tasks_pane_is_kept_for_ever() {
    assert_eq!(
        PaneContent::sanitize(Some(&json!({ "kind": "tasks" }))).to_value(),
        json!({ "kind": "tasks" })
    );
}
