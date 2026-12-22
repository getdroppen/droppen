use serde_json::json;

use super::*;
use crate::schedule::model::{ScheduleAfterRun, StartSessionAction};
use droppen_http::openapi_ext::{Nullable, Optional};
use droppen_sessions::Source;

/// A whole definition, with `changes` laid over it: a key's value, or a key
/// of the trigger or the action by its path.
fn definition(changes: &[(&str, Value)]) -> Value {
    let mut definition = json!({
        "name": "nightly",
        "trigger": {"cron": "0 9 * * *"},
        "action": {"kind": "start_session", "source": "claude", "cwd": "/w", "prompt": "go"},
        "overlap": "skip",
        "missed": "skip",
        "createdAt": "2027-01-01T00:00:00.000Z",
        "updatedAt": "2027-01-01T00:00:00.000Z",
    });
    for (path, value) in changes {
        match path.split_once('.') {
            Some((object, key)) => definition[object][key] = value.clone(),
            None => definition[*path] = value.clone(),
        }
    }
    definition
}

/// What is not known of an active schedule with `changes`.
fn of(changes: &[(&str, Value)]) -> Vec<String> {
    unknown("active", &definition(changes).to_string())
}

/// An action with every option set.
fn every_option() -> ScheduleAction {
    let set = |value: &str| Optional(Some(value.to_string()));
    ScheduleAction::StartSession(StartSessionAction {
        source: Source::Claude,
        cwd: "/w".into(),
        prompt: "go".into(),
        model: Nullable(Some("opus".into())),
        effort: Nullable(Some("high".into())),
        permission: Nullable(Some("auto".into())),
        acp_agent: set("agent"),
        account: set("local"),
        title: set("nightly {date}"),
        report_to: set("claude/boss"),
        status_receipts: Optional(Some(false)),
        after_run: Optional(Some(ScheduleAfterRun::Archive)),
    })
}

#[test]
fn everything_this_binary_writes_is_known_to_it() {
    let mut body = Body {
        name: "nightly".into(),
        jitter_seconds: 30,
        expires_at: Some("2027-03-12T00:00:00.000Z".into()),
        max_runs: Some(3),
        problem: Some("why".into()),
        ..Body::default()
    };
    body.set_action(&every_option());
    for trigger in [
        ScheduleTrigger::Cron("0 9 * * *".into()),
        ScheduleTrigger::At("2027-03-12T00:00:00.000Z".into()),
    ] {
        body.set_trigger(&trigger);
        let payload = serde_json::to_string(&body).expect("json");
        for state in ["active", "paused", "completed", "expired"] {
            assert_eq!(unknown(state, &payload), Vec::<String>::new(), "{state} {payload}");
        }
    }
    assert!(of(&[]).is_empty(), "a definition without the keys that are not set");
}

/// Everything a newer release can put where this one does not look for it is
/// a reason not to run, and is named.
#[test]
fn whatever_a_newer_release_added_is_named() {
    // Written out, so that changing the constant turns this red.
    let long = "x".repeat(41);
    let cases: Vec<(Vec<(&str, Value)>, Vec<&str>)> = vec![
        // A key: in the definition, the trigger, the action.
        (vec![("onlyOnPower", json!(true))], vec!["onlyOnPower"]),
        (vec![("trigger.timezone", json!("Europe/Berlin"))], vec!["trigger.timezone"]),
        (vec![("action.sandbox", json!({"network": false}))], vec!["action.sandbox"]),
        // False and empty say something; only `null` says nothing.
        (vec![("action.confirm", json!(false))], vec!["action.confirm"]),
        (vec![("action.tags", json!([]))], vec!["action.tags"]),
        // A value of a key it has.
        (vec![("overlap", json!("queue"))], vec!["overlap \"queue\""]),
        (vec![("missed", json!("run_all"))], vec!["missed \"run_all\""]),
        (vec![("action.afterRun", json!("delete"))], vec!["action.afterRun \"delete\""]),
        (vec![("action.source", json!("another"))], vec!["action.source \"another\""]),
        (vec![("action.statusReceipts", json!("errors"))], vec!["action.statusReceipts \"errors\""]),
        (vec![("maxRuns", json!({"per": "day"}))], vec!["maxRuns"]),
        (vec![("overlap", json!(long))], vec!["overlap"]),
        // Another kind of trigger or action, whatever else it holds.
        (vec![("trigger", json!({"event": "push"}))], vec!["trigger.event"]),
        (
            vec![("trigger", json!({"cron": "0 9 * * *", "at": "2027-03-12T00:00:00Z"}))],
            vec!["trigger"],
        ),
        (vec![("trigger", json!({}))], vec!["trigger"]),
        (vec![("trigger", json!("0 9 * * *"))], vec!["trigger"]),
        (
            vec![("action", json!({"kind": "send_message", "target": "claude/a", "message": "hi"}))],
            vec!["action.kind \"send_message\""],
        ),
        (vec![("action", json!({"source": "claude"}))], vec!["action.kind"]),
        (vec![("action", Value::Null)], vec!["action"]),
        // Less than an action needs.
        (vec![("action", json!({"kind": "start_session", "source": "claude"}))], vec!["action"]),
        (vec![("action.prompt", Value::Null)], vec!["action"]),
        // All of it is named, not the first only.
        (
            vec![
                ("overlap", json!("queue")),
                ("trigger.timezone", json!("UTC")),
                ("action.a", json!(1)),
                ("action.b", json!(2)),
            ],
            vec!["overlap \"queue\"", "trigger.timezone", "action.a", "action.b"],
        ),
    ];
    for (changes, expected) in cases {
        assert_eq!(of(&changes), expected, "{changes:?}");
    }
    assert_eq!(unknown("suspended", &definition(&[]).to_string()), ["state \"suspended\""]);
    assert_eq!(unknown("active", "not json"), ["definition"]);
    assert_eq!(unknown("active", "[]"), ["definition"]);
}

/// A schedule that does not use a newer release's option runs here: the option
/// is absent or `null` in it, or it is one that release said may be ignored.
#[test]
fn an_unused_or_ignorable_key_is_no_reason_not_to_run() {
    let unused = [
        ("onlyOnPower", Value::Null),
        ("trigger.timezone", Value::Null),
        ("action.sandbox", Value::Null),
    ];
    assert_eq!(of(&unused), Vec::<String>::new());

    let used = [
        ("note", json!("ask first")),
        ("trigger.note", json!("mornings")),
        ("action.note", json!({"by": "someone"})),
    ];
    assert_eq!(of(&used), ["note", "trigger.note", "action.note"]);
    let mut named = used.to_vec();
    named.push(("ignorable", json!(["note", "trigger.note", "action.note"])));
    assert_eq!(of(&named), Vec::<String>::new());
}

/// The list names paths, and only keys this binary does not have: naming one
/// says nothing about a key of the same name elsewhere, and cannot make a
/// value or a state that is not known pass.
#[test]
fn only_the_path_that_is_named_may_be_ignored() {
    let only = |paths: Value, changes: &[(&str, Value)]| {
        let mut changes = changes.to_vec();
        changes.push(("ignorable", paths));
        of(&changes)
    };
    let timezones = [
        ("timezone", json!("UTC")),
        ("trigger.timezone", json!("UTC")),
        ("action.timezone", json!("UTC")),
    ];
    assert_eq!(only(json!(["timezone"]), &timezones), ["trigger.timezone", "action.timezone"]);
    assert_eq!(only(json!(["action.timezone"]), &timezones), ["timezone", "trigger.timezone"]);
    assert_eq!(only(json!(["trigger.timezone"]), &timezones), ["timezone", "action.timezone"]);

    assert_eq!(only(json!(["overlap"]), &[("overlap", json!("queue"))]), ["overlap \"queue\""]);
    assert_eq!(
        only(json!(["action.afterRun"]), &[("action.afterRun", json!("delete"))]),
        ["action.afterRun \"delete\""]
    );
    assert_eq!(
        only(json!(["action", "action.kind"]), &[("action", json!({"kind": "send_message"}))]),
        ["action.kind \"send_message\""]
    );
    assert_eq!(only(json!(["trigger.event"]), &[("trigger", json!({"event": "push"}))]), ["trigger"]);
    // A list this binary cannot read allows nothing.
    assert_eq!(
        only(json!({"note": true}), &[("note", json!("x"))]).len(),
        2,
        "the list itself, and the key it was to name"
    );
}

/// A key inside an object this binary has, which it would drop.
#[test]
fn a_key_deep_in_an_object_is_found_by_its_path() {
    let given = json!({"mode": "strict", "limits": {"cpu": 2, "gpu": 1, "none": null}});
    let kept = json!({"mode": "strict", "limits": {"cpu": 2}});
    let mut found = Vec::new();
    lost("action.sandbox", &given, &kept, &[], &mut found);
    assert_eq!(found, ["action.sandbox.limits.gpu"]);
    found.clear();
    lost("action.sandbox", &given, &kept, &["action.sandbox.limits.gpu".to_string()], &mut found);
    assert!(found.is_empty());
}

/// Replacing the action or the trigger of a schedule keeps the keys that may
/// be ignored, and takes nothing else over from the old one.
#[test]
fn what_may_be_ignored_outlives_a_change() {
    let stored = definition(&[
        ("trigger.note", json!("mornings")),
        ("action.note", json!("ask first")),
        ("action.title", json!("nightly")),
        ("ignorable", json!(["note", "trigger.note", "action.note"])),
        ("note", json!("kept as well")),
    ]);
    let mut body: Body = serde_json::from_value(stored).expect("a body");
    let Some(ScheduleAction::StartSession(mut action)) = body.action() else {
        panic!("an action this binary knows");
    };
    action.prompt = "something else".into();
    action.title = Optional(None);
    body.set_action(&ScheduleAction::StartSession(action));
    body.set_trigger(&ScheduleTrigger::At("2027-03-12T00:00:00.000Z".into()));

    assert_eq!(body.trigger, json!({"at": "2027-03-12T00:00:00.000Z", "note": "mornings"}));
    assert_eq!(body.action["note"], "ask first");
    assert_eq!(body.action["prompt"], "something else");
    assert_eq!(body.action.get("title"), None, "a title that was taken away stays away");
    let payload = serde_json::to_value(&body).expect("json");
    assert_eq!(payload["note"], "kept as well");
    assert_eq!(unknown("active", &payload.to_string()), Vec::<String>::new(), "and it still runs");
}

/// The keys a definition may hold in the first release that has schedules.
///
/// Red here means a key was added, which every release before it answers by
/// not running a schedule that has it set. If that is what the key is for,
/// add it to the list. If a release without it runs the schedule the same,
/// name it in `ignorable` wherever it is written as well; see the module docs.
#[test]
fn a_new_key_is_a_decision_about_every_older_release() {
    let keys = |value: Value| -> Vec<String> { value.as_object().expect("an object").keys().cloned().collect() };
    let sorted = |mut keys: Vec<String>| {
        keys.sort();
        keys
    };
    assert_eq!(
        sorted(keys(again(&Body::default()))),
        [
            "action",
            "createdAt",
            "expiresAt",
            "finishedAt",
            "ignorable",
            "jitterSeconds",
            "legacyStart",
            "maxRuns",
            "mirrored",
            "missed",
            "name",
            "overlap",
            "problem",
            "problemAt",
            "runCount",
            "trigger",
            "updatedAt"
        ]
    );
    assert_eq!(
        sorted(keys(again(&every_option()))),
        [
            "account",
            "acpAgent",
            "afterRun",
            "cwd",
            "effort",
            "kind",
            "model",
            "permission",
            "prompt",
            "reportTo",
            "source",
            "statusReceipts",
            "title"
        ]
    );
}

/// A request cannot leave something for this binary to drop: a field it does
/// not know is refused, `ignorable` with the rest, wherever it is.
#[test]
fn a_request_with_a_field_this_binary_does_not_know_is_refused() {
    use crate::schedule::model::{ScheduleCreate, ScheduleUpdate};
    let create = |changes: &[(&str, Value)]| {
        let mut body = json!({
            "trigger": {"cron": "0 9 * * *"},
            "action": {"kind": "start_session", "source": "claude", "cwd": "/w", "prompt": "go"},
        });
        for (path, value) in changes {
            match path.split_once('.') {
                Some((object, key)) => body[object][key] = value.clone(),
                None => body[*path] = value.clone(),
            }
        }
        body
    };
    serde_json::from_value::<ScheduleCreate>(create(&[("action.title", json!("t"))])).expect("a body it knows");
    for (path, value) in [
        ("ignorable", json!(["action.timezone"])),
        ("timezone", json!("UTC")),
        ("action.ignorable", json!(["action.timezone"])),
        ("action.timezone", json!("UTC")),
        ("trigger.timezone", json!("UTC")),
    ] {
        let body = create(&[(path, value)]);
        let key = path.rsplit('.').next().unwrap_or(path);
        let refused = serde_json::from_value::<ScheduleCreate>(body.clone()).expect_err(path).to_string();
        assert!(path == "trigger.timezone" || refused.contains(key), "{path}: {refused}");

        // The same field in a change, which leaves the rest alone.
        let part = path.split('.').next().unwrap_or(path);
        let patch = json!({ part: body[part] });
        assert!(serde_json::from_value::<ScheduleUpdate>(patch.clone()).is_err(), "{patch}");
    }
    let known = serde_json::from_value::<ScheduleUpdate>(json!({"action": create(&[])["action"]})).expect("a change it knows");
    assert!(known.action.0.is_some());
    assert!(serde_json::from_value::<ScheduleUpdate>(json!({"enabled": false}))
        .expect("no action")
        .action
        .is_none());
}
