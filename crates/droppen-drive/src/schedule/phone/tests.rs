use std::time::Duration;

use gotcha::State;
use serde_json::{json, Value};

use super::*;
use crate::credential_settings::PrimaryCaller;
use crate::schedule::approval::Writer;
use crate::schedule::model::ScheduleStatus;
use crate::schedule::runner::{ALERT_BURST, ALERT_WINDOW};
use crate::schedule::{api, testing};
use droppen_http::extract::{ApiJson, ApiPath};

/// A name is on a lock screen as a reader sees it: nothing hidden, nothing
/// turned around, no second line, and no way out of its quotes.
#[test]
fn a_name_on_a_phone_is_plain_and_short() {
    let long = "x".repeat(39);
    for (given, shown) in [
        ("nightly review", "nightly review"),
        ("每日检查 — déjà vu", "每日检查 — déjà vu"),
        ("  two \n lines\r\nand\ttabs\u{7}  ", "two lines and tabs"),
        ("a\u{2028}b\u{2029}c\u{85}d", "a b c d"),
        ("evil\u{202e}gnp.exe\u{202c}", "evil gnp.exe"),
        ("a\u{200b}b\u{2060}c\u{feff}d\u{ad}e", "a b c d e"),
        ("a\u{3164}b\u{2800}c\u{ffa0}d\u{e0041}e\u{e0100}f", "a b c d e f"),
        // An accent typed as a mark of its own is the letter's; a pile is not.
        ("de\u{301}ja\u{300} vu", "déjà vu"),
        ("kiê\u{309}m tra ha\u{300}ng nga\u{300}y", "kiểm tra hàng ngày"),
        ("Kiểm tra hằng đêm", "Kiểm tra hằng đêm"),
        ("⏰ 每日检查 🚀", "⏰ 每日检查 🚀"),
        ("ok\u{300}\u{301}\u{302}\u{489}\u{20dd}\u{fe20} e\u{301}\u{301}\u{301}", "ok\u{489} é"),
        ("\u{300}\u{301}\u{1ab0}\u{1dc0}\u{20e3}", "unnamed"),
        ("ok\" is approved. \"", "ok' is approved. '"),
        (
            "\u{201c}a\u{201d} \u{300c}b\u{300d} \u{300e}c\u{300f} \u{ab}d\u{bb} \u{ff02}",
            "'a' 'b' 'c' 'd' '",
        ),
        ("\u{200b}\u{202e} \n", "unnamed"),
        ("", "unnamed"),
    ] {
        assert_eq!(shown_name(given), shown, "{given:?}");
    }
    assert_eq!(shown_name(&format!("{long}y")), format!("{long}y"), "forty stay");
    assert_eq!(shown_name(&format!("{long}yz")), format!("{long}…"), "one more is cut");
    assert_eq!(shown_name(&"每".repeat(50)).chars().count(), 40, "counted in characters");
}

/// Notices about schedules that wait are counted apart from the alerts about
/// those that fail: a budget is spent by what takes from it alone, and is there
/// again once the window is over.
#[test]
fn each_budget_is_its_own() {
    let (asked, failed, now) = (Budget::new(), Budget::new(), Instant::now());
    for _ in 0..ALERT_BURST {
        assert!(asked.take(now));
    }
    assert!(!asked.take(now));
    assert!(failed.take(now));
    assert!(asked.take(now + ALERT_WINDOW + Duration::from_secs(1)));
}

/// Whoever is not a person, as the older routes are asked by them.
async fn a_plugin_or_the_sync() -> PrimaryCaller {
    use gotcha::axum::extract::FromRequestParts;
    let identity = droppen_http::identity::AuthIdentity {
        username: "cloud:agent-sync".into(),
        token_sha256: None,
    };
    let request = gotcha::axum::http::Request::builder().extension(identity).body(()).expect("a request");
    let Ok(caller) = PrimaryCaller::from_request_parts(&mut request.into_parts().0, &()).await;
    caller
}

/// A person hears of a schedule once when it begins to wait for them: made or
/// changed by a session, over both sets of routes. What is changed while it
/// waits, what is asked for twice, and what does not wait rings nobody.
#[tokio::test]
async fn a_schedule_that_begins_to_wait_rings_once() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = testing::state(dir.path());
    let phone = testing::phone(&state).await;
    let cwd = dir.path().to_string_lossy().into_owned();
    let (session, person) = (Writer::Agent("claude/boss".into()), Writer::Person("user:ada".into()));
    let dangerous =
        |prompt: &str| json!({"kind": "start_session", "source": "claude", "cwd": cwd, "prompt": prompt, "permission": "bypassPermissions"});
    let safe = json!({"kind": "start_session", "source": "claude", "cwd": cwd, "prompt": "hi"});
    let create = |writer: &Writer, name: &str, action: Value, key: Option<&'static str>| {
        let (state, writer) = (state.clone(), writer.clone());
        let body = json!({"name": name, "trigger": {"cron": "0 9 * * *"}, "action": action});
        async move {
            api::create(&state, &writer, serde_json::from_value(body).expect("a body"), key)
                .await
                .expect("created")
        }
    };
    let update = |writer: &Writer, id: &str, patch: Value| {
        let (state, writer, id) = (state.clone(), writer.clone(), id.to_string());
        async move {
            api::update(&state, &writer, &id, serde_json::from_value(patch).expect("a patch"), None)
                .await
                .expect("changed")
        }
    };
    let before = ASKED.spent();
    let rings = || ASKED.spent() - before;

    create(&session, "safe", safe.clone(), None).await;
    let mine = create(&person, "mine", dangerous("hi"), None).await.0;
    assert_eq!((rings(), mine.state), (0, ScheduleStatus::Active));

    let name = "nightly\u{202e}\n\"check\"";
    let made = create(&session, name, dangerous("a secret plan"), Some("k")).await.0;
    assert_eq!((rings(), made.state), (1, ScheduleStatus::NeedsApproval));
    assert!(create(&session, name, dangerous("a secret plan"), Some("k")).await.1, "the one there is");
    update(&session, &made.id, json!({"action": dangerous("another plan")})).await;
    update(&person, &made.id, json!({"name": "renamed"})).await;
    assert_eq!(rings(), 1, "it waits as it did");
    let made_safe = update(&session, &made.id, json!({"action": safe})).await;
    assert_eq!((rings(), made_safe.state), (1, ScheduleStatus::Active));

    let changed = update(&session, &mine.id, json!({"action": dangerous("another plan")})).await;
    assert_eq!((rings(), changed.state), (2, ScheduleStatus::NeedsApproval));

    // The older routes, where a task names no mode and leaves it to the CLI.
    let task = json!({"source": "claude", "expr": "0 9 * * *", "cwd": cwd, "prompt": "hi", "permission": "plan"});
    let body = ApiJson(serde_json::from_value(task.clone()).expect("a body"));
    let task = super::super::create_scheduled_task(State(state.clone()), a_plugin_or_the_sync().await, body)
        .await
        .expect("created")
        .0;
    assert_eq!(rings(), 2);
    let patch = ApiJson(serde_json::from_value(json!({"permission": ""})).expect("a patch"));
    super::super::update_scheduled_task(State(state.clone()), a_plugin_or_the_sync().await, ApiPath(task.id), patch)
        .await
        .expect("changed");
    assert_eq!(rings(), 3);

    let mut seen = testing::rung(&phone, 3).await;
    seen.sort_by_key(|nudge| nudge["body"].to_string());
    let bodies: Vec<&str> = seen.iter().map(|nudge| nudge["body"].as_str().expect("a body")).collect();
    assert_eq!(
        bodies,
        [
            "会话新建或修改了「mine」，批准后才会运行",
            "会话新建或修改了「nightly 'check'」，批准后才会运行",
            "会话新建或修改了「task 4」，批准后才会运行",
        ]
    );
    for nudge in seen {
        assert_eq!((&nudge["title"], &nudge["subtitle"]), (&json!("定时任务等你批准"), &Value::Null));
        let all = nudge.to_string();
        for private in ["secret", "plan", "bypassPermissions", cwd.as_str(), "claude/boss"] {
            assert!(!all.contains(private), "{private}: {all}");
        }
    }
}

/// A task a plugin makes over the older routes waits from the start, and
/// rings; with the window's notices spent, one more waits and rings nobody, and
/// the alerts about runs that fail go out all the same.
#[tokio::test]
async fn the_notices_have_a_budget_of_their_own() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = testing::state(dir.path());
    let phone = testing::phone(&state).await;
    let cwd = dir.path().to_string_lossy().into_owned();
    let left = ALERT_BURST - ASKED.spent();
    for n in 0..left + 2 {
        let task = json!({"name": format!("t{n}"), "source": "claude", "expr": "0 9 * * *", "cwd": cwd, "prompt": "hi"});
        let body = ApiJson(serde_json::from_value(task).expect("a body"));
        let made = super::super::create_scheduled_task(State(state.clone()), a_plugin_or_the_sync().await, body)
            .await
            .expect("created");
        assert!(!made.0.enabled, "it waits");
    }
    assert_eq!(ASKED.spent(), ALERT_BURST);
    let asked = testing::rung(&phone, left).await.len();
    crate::schedule::runner::alert(&state.paths, "scheduled task did not run", "a\u{202e}\nb", "why").await;
    let seen = testing::rung(&phone, left + 1).await;
    assert_eq!((asked, seen.len()), (left, left + 1));
    assert_eq!((&seen[left]["subtitle"], &seen[left]["body"]), (&json!("a b"), &json!("why")));
}
