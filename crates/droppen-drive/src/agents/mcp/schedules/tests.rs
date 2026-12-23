use std::sync::{Arc, Mutex};

use gotcha::axum::body::Bytes;
use gotcha::axum::http::{HeaderMap, Method, Uri};
use gotcha::axum::{Json, Router};

use super::super::{http_client, listed_tools, tool_definitions};
use super::*;

fn names(offered: AgentSchedules) -> Vec<&'static str> {
    tools(offered).iter().map(|tool| tool.name).collect()
}

/// `[agents] schedules` decides which tools there are, and the ones that only
/// read say so.
#[test]
fn the_switch_decides_which_tools_are_listed() {
    let reads = ["list_schedules", "list_schedule_runs"];
    assert_eq!(names(AgentSchedules::Off), Vec::<&str>::new());
    assert_eq!(names(AgentSchedules::Read), reads);
    assert_eq!(
        names(AgentSchedules::Manage),
        [
            "list_schedules",
            "list_schedule_runs",
            "create_schedule",
            "update_schedule",
            "delete_schedule",
            "run_schedule"
        ]
    );
    for tool in tools(AgentSchedules::Manage) {
        assert_eq!(
            tool.annotations.is_some_and(|hints| hints.read_only_hint),
            reads.contains(&tool.name),
            "{}",
            tool.name
        );
        assert!(!tool.name.contains("approve"));
    }
    assert_eq!(offered(), AgentSchedules::Off, "a server that did not say offers none");
}

/// Every session that lists its tools reads this list, whole and each time:
/// more of it is a choice. The bounds are what it measured, and a tenth at most.
#[test]
fn the_list_of_tools_stays_small() {
    let size = |tools: Vec<ToolDef>| serde_json::to_vec(&json!({ "tools": tools })).expect("json").len();
    let (before, after) = (size(tool_definitions()), size(listed_tools(AgentSchedules::Manage)));
    // 23,018 bytes, 4,537 of them for schedules.
    assert!(after <= 24_700, "tools/list is {after} bytes");
    assert!(after - before <= 5_000, "the schedule tools are {} bytes", after - before);
}

/// Each tool is one request, with the session's token, the schedule in the
/// path and the arguments as they came.
#[tokio::test]
async fn each_tool_is_one_request() {
    type Seen = Arc<Mutex<Vec<(String, Value)>>>;
    let seen: Seen = Arc::default();
    let app = Router::new().fallback({
        let seen = seen.clone();
        move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| async move {
            assert_eq!(headers.get("authorization").and_then(|value| value.to_str().ok()), Some("Bearer rha1.t"));
            let body = serde_json::from_slice(&body).unwrap_or(Value::Null);
            seen.lock().unwrap().push((format!("{method} {uri}"), body));
            Json(json!({ "ok": true }))
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("addr"));
    tokio::spawn(async move {
        let _ = gotcha::axum::serve(listener, app).await;
    });
    let client = http_client().expect("the client");
    let unknown = json!({ "trigger": { "cron": "0 9 * * *" }, "action": { "cwd": "/w", "prompt": "go" }, "timezone": "UTC" });
    for (name, args, request, body) in [
        ("list_schedules", Value::Null, "GET /api/agents/schedules", Value::Null),
        (
            "list_schedules",
            json!({ "createdBy": "self", "limit": 5, "state": null, "cwd": "" }),
            "GET /api/agents/schedules?createdBy=self&limit=5",
            Value::Null,
        ),
        ("create_schedule", unknown.clone(), "POST /api/agents/schedules", unknown),
        (
            "update_schedule",
            json!({ "id": "s-1", "action": { "title": null } }),
            "PATCH /api/agents/schedules/s-1",
            json!({ "action": { "title": null } }),
        ),
        ("delete_schedule", json!({ "id": "s-1" }), "DELETE /api/agents/schedules/s-1", Value::Null),
        (
            "list_schedule_runs",
            json!({ "id": "s-1", "limit": 2 }),
            "GET /api/agents/schedules/s-1/runs?limit=2",
            Value::Null,
        ),
        (
            "run_schedule",
            json!({ "id": " s-1 " }),
            "POST /api/agents/schedules/s-1/run",
            Value::Null,
        ),
    ] {
        let result = call(&client, &base, "rha1.t", name, &args).await.expect("a schedule tool");
        assert!(!result.is_error, "{name}: {}", result.content[0].text);
        assert_eq!(seen.lock().unwrap().pop(), Some((request.to_string(), body)), "{name}");
    }
    for id in [
        json!(null),
        json!(""),
        json!("../sessions"),
        json!("s-1/approve"),
        json!("s?x=1"),
        json!(7),
    ] {
        let result = call(&client, &base, "rha1.t", "run_schedule", &json!({ "id": id }))
            .await
            .expect("a schedule tool");
        assert!(result.is_error, "{id}");
    }
    assert!(seen.lock().unwrap().is_empty(), "no request for what is not an id");
    assert!(
        call(&client, &base, "rha1.t", "approve_schedule", &json!({ "id": "s-1" }))
            .await
            .is_none(),
        "there is no such tool"
    );
}
