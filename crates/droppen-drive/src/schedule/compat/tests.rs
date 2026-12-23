use serde_json::json;

use super::*;
use crate::schedule::model::{
    Parties, ScheduleAfterRun, ScheduleApproval, ScheduleIfBusy, ScheduleMissed, ScheduleOverlap, SendMessageAction, StartSessionAction,
};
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

/// What is not known of a schedule in `state` with `payload`.
fn unknown(state: &str, payload: &str) -> Vec<String> {
    read(state, payload).1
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

/// A message with every option set.
fn every_message_option() -> ScheduleAction {
    ScheduleAction::SendMessage(SendMessageAction {
        target: "claude/a".into(),
        message: "hi".into(),
        if_busy: Optional(Some(ScheduleIfBusy::Skip)),
    })
}

/// A definition with every key set, written out whole: a field added to
/// [`Body`] does not compile here until it is in it, which is what
/// [`a_new_key_is_a_decision_about_every_older_release`] sees it by.
fn every_key() -> Body {
    Body {
        name: "nightly".into(),
        trigger: json!({"cron": "0 9 * * *"}),
        jitter_seconds: 30,
        action: again(&every_option()),
        overlap: Some(ScheduleOverlap::Allow),
        missed: Some(ScheduleMissed::RunOnce),
        expires_at: Some("2027-03-12T00:00:00.000Z".into()),
        max_runs: Some(3),
        run_count: 1,
        legacy_start: true,
        mirrored: true,
        created_at: "2027-01-01T00:00:00.000Z".into(),
        updated_at: "2027-01-01T00:00:00.000Z".into(),
        finished_at: Some("2027-03-12T00:00:00.000Z".into()),
        problem: Some("why".into()),
        problem_at: Some("2027-01-01T00:00:00.000Z".into()),
        approval: Some(ScheduleApproval {
            asked_by: "claude/boss".into(),
            asked_at: "2027-01-01T00:00:00.000Z".into(),
            changed: vec!["prompt".into()],
            then: ScheduleStatus::Active,
        }),
        parties: Parties {
            created_by: Some("claude/boss".into()),
            create_key: Some("k".into()),
            written_by: Some("claude/boss".into()),
            notify_on_failure: Some("claude/boss".into()),
            told_failure: Some("why".into()),
        },
        ignorable: vec!["note".into()],
        extra: Map::new(),
    }
}

fn keys(value: &Value) -> Vec<String> {
    let mut keys: Vec<String> = value.as_object().expect("an object").keys().cloned().collect();
    keys.sort();
    keys
}

#[test]
fn everything_this_binary_writes_is_known_to_it() {
    let mut body = every_key();
    for trigger in [
        ScheduleTrigger::Cron("0 9 * * *".into()),
        ScheduleTrigger::At("2027-03-12T00:00:00.000Z".into()),
    ] {
        body.set_trigger(&trigger);
        let payload = serde_json::to_string(&body).expect("json");
        for state in ["active", "paused", "completed", "expired", "needs_approval"] {
            assert_eq!(read(state, &payload), (Some(body.clone()), Vec::new()), "{state} {payload}");
        }
    }
    assert!(of(&[]).is_empty(), "a definition without the keys that are not set");
}

/// What is stored, as text: the keys and their order are what older and later
/// releases read, however [`Body`] is put together here.
#[test]
fn the_stored_text_stays_as_it_is() {
    // As written by a release without approvals, then what this one adds.
    let start = r#"{"name":"nightly","trigger":{"cron":"0 9 * * *"},"jitterSeconds":30,"action":{"kind":"start_session","source":"claude","cwd":"/w","prompt":"go","model":"opus","effort":"high","permission":"auto","acpAgent":"agent","account":"local","title":"nightly {date}","reportTo":"claude/boss","statusReceipts":false,"afterRun":"archive"},"overlap":"allow","missed":"run_once","expiresAt":"2027-03-12T00:00:00.000Z","maxRuns":3,"runCount":1,"legacyStart":true,"mirrored":true,"createdAt":"2027-01-01T00:00:00.000Z","updatedAt":"2027-01-01T00:00:00.000Z","finishedAt":"2027-03-12T00:00:00.000Z","problem":"why","problemAt":"2027-01-01T00:00:00.000Z","#;
    let end = r#""ignorable":["note"]}"#;
    let ours = r#""approval":{"askedBy":"claude/boss","askedAt":"2027-01-01T00:00:00.000Z","changed":["prompt"],"then":"active"},"createdBy":"claude/boss","createKey":"k","writtenBy":"claude/boss","notifyOnFailure":"claude/boss","toldFailure":"why","#;
    let unset = r#""approval":null,"createdBy":null,"createKey":null,"#;

    let whole = every_key();
    let mut before = every_key();
    before.approval = None;
    before.parties = Parties::default();
    let text = |body: &Body| serde_json::to_string(body).expect("json");
    assert_eq!(text(&whole), format!("{start}{ours}{end}"));
    assert_eq!(text(&before), format!("{start}{unset}{end}"));
    for (payload, body) in [
        (format!("{start}{ours}{end}"), &whole),
        (format!("{start}{unset}{end}"), &before),
        (format!("{start}{end}"), &before),
    ] {
        assert_eq!(read("active", &payload), (Some(body.clone()), Vec::new()), "{payload}");
    }
}

/// A message as it is stored, and what the release before it makes of that:
/// `action.kind` is the one thing it does not know, and enough not to run it.
#[test]
fn the_stored_text_of_a_message_stays_as_it_is() {
    let mut body = Body {
        name: "wake up".into(),
        ..Body::default()
    };
    body.set_trigger(&ScheduleTrigger::Cron("0 9 * * *".into()));
    body.set_action(&every_message_option());
    body.set_written_by(Some("claude/boss"));
    body.set_created_by("claude/boss", None);
    let text = serde_json::to_value(&body).expect("json");
    assert_eq!(
        text["action"].to_string(),
        r#"{"kind":"send_message","target":"claude/a","message":"hi","ifBusy":"skip"}"#
    );
    assert_eq!(
        (&text["writtenBy"], &text["ignorable"]),
        (&json!("claude/boss"), &json!(["writtenBy", "createdBy", "createKey"]))
    );
    assert_eq!(read("active", &text.to_string()), (Some(body.clone()), Vec::new()));

    // Written once, whoever writes it again; gone with its key.
    body.set_written_by(Some("claude/other"));
    body.set_created_by("claude/boss", Some("k"));
    assert_eq!(body.ignorable, ["writtenBy", "createdBy", "createKey"]);
    body.set_written_by(None);
    assert_eq!(body.ignorable, ["createdBy", "createKey"]);
    assert_eq!(
        serde_json::to_value(&body).expect("json").get("writtenBy"),
        None,
        "one that sends no message has no such key"
    );
}

/// Whatever a key holds, a schedule reads whole or says what of it does not:
/// none runs that this binary cannot read, and none is held without a reason.
/// `null` in a key is as good as no such key, and what the definition says may
/// be ignored changes nothing about the keys this binary has.
#[test]
fn a_schedule_reads_whole_or_says_why_not() {
    let values = [
        json!(null),
        json!(false),
        json!(0),
        json!(-1),
        json!(1.5),
        json!(""),
        json!("x"),
        json!([]),
        json!([null]),
        json!({}),
        json!({"a": 1}),
    ];
    let mut known = keys(&again(&every_key()));
    known.extend(["trigger.cron", "trigger.at", "action.kind"].map(String::from));
    known.extend(StartSessionAction::KEYS.map(|key| format!("action.{key}")));
    let newer = ["onlyOnPower", "trigger.timezone", "action.sandbox"].map(String::from);
    let needed = [
        "trigger",
        "trigger.cron",
        "action",
        "action.kind",
        "action.source",
        "action.cwd",
        "action.prompt",
    ];
    for path in known.iter().chain(&newer) {
        for value in &values {
            let definition = definition(&[(path, value.clone())]);
            let (body, unknown) = read("active", &definition.to_string());
            let whole = body.as_ref().is_some_and(|body| body.trigger().is_some() && body.action().is_some());
            assert!(whole || !unknown.is_empty(), "{path}: {value}: it does not read, and no reason is given");
            assert!(unknown.iter().all(|what| !what.is_empty()), "{path}: {value}: {unknown:?}");
            if value.is_null() {
                assert_eq!(unknown.is_empty(), !needed.contains(&path.as_str()), "{path}: {unknown:?}");
            }
            if path == "ignorable" {
                continue;
            }
            let excused = of(&[(path, value.clone()), ("ignorable", json!([path]))]);
            match newer.contains(path) {
                true => assert!(excused.is_empty(), "{path}: {value}: {excused:?}"),
                false => assert_eq!(excused, unknown, "{path}: {value}: only a key this binary does not have can be ignored"),
            }
        }
    }
}

/// A key of its own that is `null` reads as the default, whatever its type.
#[test]
fn a_null_reads_as_a_key_that_is_not_there() {
    let whole = again(&every_key());
    for key in keys(&whole) {
        if key == "trigger" || key == "action" {
            continue;
        }
        let (mut null, mut absent) = (whole.clone(), whole.clone());
        null[key.as_str()] = Value::Null;
        absent.as_object_mut().expect("an object").remove(&key);
        let (body, unknown) = read("active", &null.to_string());
        assert_eq!((body.is_some(), unknown), (true, Vec::new()), "{key}");
        assert_eq!(body, read("active", &absent.to_string()).0, "{key}");
    }
    let (body, _) = read(
        "active",
        &definition(&[("ignorable", Value::Null), ("onlyOnPower", Value::Null)]).to_string(),
    );
    let back = again(&body.expect("it reads"));
    assert!(back["ignorable"] == json!([]) && back.get("onlyOnPower") == Some(&Value::Null), "{back}");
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
            vec![("action", json!({"kind": "wave_at", "target": "claude/a", "message": "hi"}))],
            vec!["action.kind \"wave_at\""],
        ),
        (vec![("action", json!({"source": "claude"}))], vec!["action.kind"]),
        (vec![("action", Value::Null)], vec!["action"]),
        // What it does not know of a message, or misses.
        (
            vec![(
                "action",
                json!({"kind": "send_message", "target": "claude/a", "message": "hi", "ifBusy": "steer"}),
            )],
            vec!["action.ifBusy \"steer\""],
        ),
        (
            vec![(
                "action",
                json!({"kind": "send_message", "target": "claude/a", "message": "hi", "cwd": "/w"}),
            )],
            vec!["action.cwd"],
        ),
        (vec![("action", json!({"kind": "send_message", "target": "claude/a"}))], vec!["action"]),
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
        only(json!(["action", "action.kind"]), &[("action", json!({"kind": "wave_at"}))]),
        ["action.kind \"wave_at\""]
    );
    assert_eq!(only(json!(["trigger.event"]), &[("trigger", json!({"event": "push"}))]), ["trigger"]);
    // Another kind of trigger beside the one that reads, in a shape of its own.
    assert_eq!(
        only(json!(["trigger.at"]), &[("trigger.at", json!({"until": "2027-01-01"}))]),
        ["trigger.at"]
    );
    assert_eq!(
        only(
            json!(["trigger.cron"]),
            &[("trigger", json!({"cron": ["0 9 * * *"], "at": "2027-03-12T00:00:00Z"}))]
        ),
        ["trigger.cron"]
    );
    // A list this binary cannot read allows nothing.
    assert_eq!(
        only(json!({"note": true}), &[("note", json!("x"))]).len(),
        2,
        "the list itself, and the key it was to name"
    );
}

/// A key inside an object or a list this binary has, which it would drop.
#[test]
fn a_key_deep_inside_a_value_is_found_by_its_path() {
    let lost = |given: Value, kept: Value, ignorable: &[&str]| {
        let ignorable: Vec<String> = ignorable.iter().map(|path| path.to_string()).collect();
        let mut reader = Reader::new(&ignorable);
        reader.lost("action.sandbox", &given, Some(&kept));
        reader.found
    };
    let given = json!({"mode": "strict", "limits": {"cpu": 2, "gpu": 1, "none": null}});
    let kept = json!({"mode": "strict", "limits": {"cpu": 2}});
    assert_eq!(lost(given.clone(), kept.clone(), &[]), ["action.sandbox.limits.gpu"]);
    assert!(lost(given, kept, &["action.sandbox.limits.gpu"]).is_empty());

    // Every element of a list, each path once.
    let given = json!([{"kind": "a", "deny": true}, {"kind": "b"}, null, {"kind": "c", "deny": true, "when": [{"on": 1}]}]);
    let kept = json!([{"kind": "a"}, {"kind": "b"}, null, {"kind": "c", "when": [{}]}]);
    assert_eq!(lost(given.clone(), kept.clone(), &[]), ["action.sandbox.deny", "action.sandbox.when.on"]);
    assert_eq!(lost(given.clone(), kept.clone(), &["action.sandbox.deny"]), ["action.sandbox.when.on"]);
    assert!(lost(kept.clone(), kept, &[]).is_empty(), "nothing is lost of what it knows");
    // Elements it left out: the list itself, which it has, so none may be ignored.
    for kept in [json!([{"kind": "a"}]), json!(null)] {
        assert_eq!(lost(given.clone(), kept, &["action.sandbox"]), ["action.sandbox"]);
    }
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

/// A key this binary knows is as the change has it, whatever the definition
/// says may be ignored of it: the release that wrote that did not know which
/// keys this one has.
#[test]
fn what_was_cleared_stays_cleared() {
    let stored = definition(&[
        ("action.title", json!("old")),
        ("action.note", json!("ask first")),
        ("action.gone", Value::Null),
        ("action.other", json!("not to be ignored")),
        ("ignorable", json!(["trigger.cron", "action.title", "action.note", "action.gone"])),
    ]);
    let mut body: Body = serde_json::from_value(stored).expect("a body");
    let plain = ScheduleAction::StartSession(StartSessionAction::new(Source::Codex, "/w".into(), "go".into()));
    body.set_action(&plain);
    let mut expected = again(&plain);
    expected["note"] = json!("ask first");
    assert_eq!(body.action, expected);
    body.set_trigger(&ScheduleTrigger::At("2027-03-12T00:00:00.000Z".into()));
    assert_eq!(body.trigger, json!({"at": "2027-03-12T00:00:00.000Z"}), "of one kind, not of two");
}

/// Of an action of another kind nothing is kept.
#[test]
fn another_kind_of_action_takes_nothing_over() {
    let mut body: Body = serde_json::from_value(definition(&[
        (
            "action",
            json!({"kind": "wave_at", "target": "claude/a", "message": "hi", "note": "ask first"}),
        ),
        ("ignorable", json!(["action.note", "action.target"])),
    ]))
    .expect("a body");
    let plain = ScheduleAction::StartSession(StartSessionAction::new(Source::Claude, "/w".into(), "go".into()));
    body.set_action(&plain);
    assert_eq!(body.action, again(&plain));
    body.set_action(&every_message_option());
    assert_eq!(body.action, again(&every_message_option()), "nor of one it knows");
}

/// Keys go where they were, and an object that was taken away is not brought
/// back for one of them.
#[test]
fn a_kept_key_goes_back_to_its_own_place() {
    let old = json!({"limits": {"cpu": 2, "gpu": 1}, "gone": {"gpu": 1}});
    let mut new = json!({"limits": {"cpu": 3}, "mode": "strict"});
    fill("action", &old, &mut new, &|path| path.ends_with(".gpu"));
    assert_eq!(new, json!({"limits": {"cpu": 3, "gpu": 1}, "mode": "strict"}));
}

/// The keys a definition may hold.
///
/// Red here means a key was added, which every release before it answers by
/// not running a schedule that has it set. If that is what the key is for,
/// add it to the list, or to the action's `KEYS`. If a release without
/// it runs the schedule the same, name it in `ignorable` wherever it is written
/// as well; see the module docs.
#[test]
fn a_new_key_is_a_decision_about_every_older_release() {
    assert_eq!(
        keys(&again(&every_key())),
        [
            "action",
            "approval",
            "createKey",
            "createdAt",
            "createdBy",
            "expiresAt",
            "finishedAt",
            "ignorable",
            "jitterSeconds",
            "legacyStart",
            "maxRuns",
            "mirrored",
            "missed",
            "name",
            "notifyOnFailure",
            "overlap",
            "problem",
            "problemAt",
            "runCount",
            "toldFailure",
            "trigger",
            "updatedAt",
            "writtenBy"
        ]
    );
    // Who created it, who wrote its message and whom its failures are told to
    // change no run, and say so.
    let mut created = Body::default();
    created.set_created_by("claude/boss", Some("k"));
    created.set_written_by(Some("claude/boss"));
    created.set_notify_on_failure(Some("claude/boss"));
    created.set_told_failure(Some("why".into()));
    assert_eq!(
        created.ignorable,
        ["createdBy", "createKey", "writtenBy", "notifyOnFailure", "toldFailure"]
    );
    // The same session has been told; another one has not, nor has none.
    created.set_notify_on_failure(Some("claude/boss"));
    assert_eq!(created.parties.told_failure.as_deref(), Some("why"));
    created.set_notify_on_failure(Some("claude/other"));
    assert_eq!(created.parties.told_failure, None);
    assert_eq!(created.ignorable, ["createdBy", "createKey", "writtenBy", "notifyOnFailure"]);
    created.set_told_failure(Some("why".into()));
    created.set_notify_on_failure(None);
    assert_eq!((&created.parties.notify_on_failure, &created.parties.told_failure), (&None, &None));
    assert_eq!(created.ignorable, ["createdBy", "createKey", "writtenBy"]);
    let mut action = StartSessionAction::KEYS.to_vec();
    action.push("kind");
    action.sort_unstable();
    assert_eq!(keys(&again(&every_option())), action);
    let mut message = SendMessageAction::KEYS.to_vec();
    message.push("kind");
    message.sort_unstable();
    assert_eq!(keys(&again(&every_message_option())), message);
    for trigger in [ScheduleTrigger::Cron(String::new()), ScheduleTrigger::At(String::new())] {
        let key = match trigger {
            ScheduleTrigger::Cron(_) => "cron",
            ScheduleTrigger::At(_) => "at",
        };
        assert_eq!(keys(&again(&trigger)), [key]);
        assert!(ScheduleTrigger::has_key(key), "{key}");
    }
    assert!(!ScheduleTrigger::has_key("event"));
}

/// A request cannot leave something for this binary to drop: a field it does
/// not know is refused, `ignorable` with the rest, wherever it is and `null`
/// or not. A field it does know may be `null`. What is said names the place and
/// not the field, which may be a secret in the wrong place.
#[test]
fn a_request_with_a_field_this_binary_does_not_know_is_refused() {
    use crate::schedule::model::{ScheduleCreate, ScheduleUpdate};
    use droppen_http::extract::deserialize_json;
    let create = |changes: &[(&str, Value)]| {
        let mut body = json!({
            "trigger": {"cron": "0 9 * * *"},
            "action": {"kind": "start_session", "source": "claude", "cwd": "/w", "prompt": "go"},
        });
        for (path, value) in changes {
            match path.split_once('.') {
                Some((object, key)) => body[object][key] = value.clone(),
                None => body[path] = value.clone(),
            }
        }
        body
    };
    let bytes = |body: &Value| body.to_string().into_bytes();
    let known = |body: &Value| deserialize_json::<ScheduleCreate>(&bytes(body)).unwrap_or_else(|refused| panic!("{body}: {refused:?}"));
    known(&create(&[("action.title", json!("t"))]));
    for key in [
        "model",
        "effort",
        "permission",
        "acpAgent",
        "account",
        "title",
        "reportTo",
        "statusReceipts",
        "afterRun",
    ] {
        known(&create(&[(&format!("action.{key}"), Value::Null)]));
    }
    let at = "2027-03-12T00:00:00Z";
    let one_shot = known(&create(&[("trigger", json!({"cron": null, "at": at}))]));
    assert_eq!(one_shot.trigger, ScheduleTrigger::At(at.into()));

    let mut refused = Vec::new();
    for value in [json!("UTC"), json!(["action.timezone"]), Value::Null] {
        for (path, says) in [
            ("ignorable", "invalid JSON body: unknown field"),
            ("timezone", "invalid JSON body: unknown field"),
            ("action.ignorable", "action: unknown field"),
            ("action.timezone", "action: unknown field"),
            ("trigger.timezone", "trigger: unknown field"),
        ] {
            refused.push((path, value.clone(), says));
        }
    }
    refused.extend([
        ("trigger.at", json!(at), "trigger: exactly one field is allowed"),
        ("trigger", json!({}), "trigger: exactly one field is allowed"),
        ("trigger.cron", Value::Null, "trigger: exactly one field is allowed"),
        ("trigger.cron", json!(5), "trigger.cron: invalid type"),
        ("trigger", json!("0 9 * * *"), "trigger: invalid type"),
    ]);
    for (path, value, says) in refused {
        let body = create(&[(path, value)]);
        let error = deserialize_json::<ScheduleCreate>(&bytes(&body)).expect_err(path).to_string();
        assert_eq!(error, says, "{body}");

        // The same field in a change, which leaves the rest alone.
        let part = path.split('.').next().unwrap_or(path);
        let patch = json!({ part: body[part] });
        let error = deserialize_json::<ScheduleUpdate>(&bytes(&patch)).expect_err(path).to_string();
        assert_eq!(error, says, "{patch}");
    }

    let change = deserialize_json::<ScheduleUpdate>(&bytes(&create(&[]))).expect("a change it knows");
    assert!(change.action.0.is_some());
    assert_eq!(change.trigger.0, Some(ScheduleTrigger::Cron("0 9 * * *".into())));
    let change = deserialize_json::<ScheduleUpdate>(br#"{"enabled": false, "trigger": null, "action": null}"#).expect("neither");
    assert!(change.action.is_none() && change.trigger.is_none());
}
