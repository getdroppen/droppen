use super::*;
use serde_json::json;

#[test]
fn file_locations_survive_layout_sanitization_without_unrelated_fields() {
    let content = json!({ "kind": "files", "path": "/home/me/my files", "file": "/home/me/my files/a.png" });
    assert_eq!(PaneContent::sanitize(Some(&content)).to_value(), content);
    let mut input = content.clone();
    input["extra"] = json!("discard");
    assert_eq!(PaneContent::sanitize(Some(&input)).to_value(), content);
    let layout = json!({ "type": "leaf", "id": "files-1", "content": content });
    assert_eq!((Some(&layout)).sanitize_node(&mut 6), layout);
}

#[test]
fn a_pane_keeps_the_device_it_is_on() {
    for content in [
        json!({ "kind": "session", "source": "claude", "id": "s1", "machine": "d-7f3a" }),
        json!({ "kind": "chat", "chatKind": "codex", "id": "c1", "machine": "d-7f3a" }),
        json!({ "kind": "terminal", "id": "t1", "machine": "m-old-style" }),
        json!({ "kind": "files", "path": "/srv", "machine": "d-7f3a" }),
        json!({ "kind": "picker", "machine": "d-7f3a" }),
        json!({ "kind": "new-session", "machine": "d-7f3a" }),
        json!({ "kind": "plugin", "plugin": "tasks", "pane": "checklist", "machine": "d-7f3a" }),
    ] {
        assert_eq!(PaneContent::sanitize(Some(&content)).to_value(), content, "{content}");
        let layout = json!({ "type": "leaf", "id": "p", "content": content });
        assert_eq!((Some(&layout)).sanitize_layout(), layout);
    }
    // Absent — every layout from before, and a page with one device — stays absent.
    let plain = json!({ "kind": "session", "source": "claude", "id": "s1" });
    assert_eq!(PaneContent::sanitize(Some(&plain)).to_value(), plain);
    let starting = json!({ "kind": "new-session" });
    assert_eq!(
        PaneContent::sanitize(Some(&starting)).to_value(),
        starting,
        "a session being started stays one"
    );
    let mut extra = starting.clone();
    extra["id"] = json!("s1");
    assert_eq!(PaneContent::sanitize(Some(&extra)).to_value(), starting, "and carries nothing else");
}

#[test]
fn an_unusable_device_is_dropped_and_the_pane_kept() {
    let plain = json!({ "kind": "terminal", "id": "t1" });
    for machine in [
        Value::Null,
        json!(7),
        json!(""),
        json!("a\u{0}b"),
        json!("line\nbreak"),
        json!("d-\u{202E}evil"),
        json!("d-\u{200B}7f3a"),
        json!("\u{FEFF}d-7f3a"),
        json!("d-7f3a\u{2066}"),
        json!("d".repeat(201)),
        json!({ "id": "d-1" }),
    ] {
        let mut content = plain.clone();
        content["machine"] = machine.clone();
        assert_eq!(PaneContent::sanitize(Some(&content)).to_value(), plain, "{machine}");
    }
    // Kinds that are on no device of their own never carry one.
    let tasks = PaneContent::sanitize(Some(&json!({ "kind": "tasks", "machine": "d-7f3a" }))).to_value();
    assert_eq!(tasks, json!({ "kind": "tasks" }));
    // A plugin pane with an unusable device drops the device and keeps the pane.
    let plugin = PaneContent::sanitize(Some(
        &json!({ "kind": "plugin", "plugin": "tasks", "pane": "checklist", "machine": "bad\nline" }),
    ))
    .to_value();
    assert_eq!(plugin, json!({ "kind": "plugin", "plugin": "tasks", "pane": "checklist" }));
    // A session that degrades to a picker does not take its device along.
    let broken = PaneContent::sanitize(Some(&json!({ "kind": "session", "source": "nope", "id": "s1", "machine": "d-7f3a" }))).to_value();
    assert_eq!(broken, picker());
}

#[test]
fn malformed_optional_locations_do_not_break_the_file_browser() {
    for path in [Value::Null, json!(123), json!(""), json!("bad\0path"), json!("a".repeat(4097))] {
        assert_eq!(
            PaneContent::sanitize(Some(&json!({ "kind": "files", "path": path, "file": [] }))).to_value(),
            json!({ "kind": "files" })
        );
    }
    assert_eq!(
        PaneContent::sanitize(Some(&json!({ "kind": "files", "path": "~" }))).to_value(),
        json!({ "kind": "files", "path": "~" })
    );
}
