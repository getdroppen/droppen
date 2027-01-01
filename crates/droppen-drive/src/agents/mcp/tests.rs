use super::*;
use gotcha::axum::{
    extract::Query,
    routing::{get, post},
    Json, Router,
};
use std::collections::HashMap;
use std::io::Cursor;

/// Calls on one connection answered as they are done.
mod concurrent;
/// How long each tool waits for the server.
mod timeouts;

/// Serve `raw_input`'s lines: the answers, by id, those with none first in
/// the order they were written. A call is answered once it is done
/// ([`serve_lines`]), so calls to the server may be answered out of turn.
async fn run_framed_lines(raw_input: &[u8], limit: usize, base_url: &str) -> Vec<Value> {
    let mut cursor = Cursor::new(raw_input);
    let (tx, rx) = mpsc::channel(32);
    while let Some(line) = read_bounded_line(&mut cursor, limit).expect("read") {
        tx.send(Ok(line)).await.expect("send");
    }
    drop(tx);

    let mut output = Vec::new();
    let client = http_client().expect("the client");
    let creds = Credentials::Inline {
        base_url: base_url.to_string(),
        token: "rha1.test-token".to_string(),
    };
    serve_lines(rx, &mut output, &client, &creds).await.expect("serve");
    let mut answers: Vec<Value> = String::from_utf8(output)
        .expect("utf8")
        .lines()
        .map(|l| serde_json::from_str(l).expect("json"))
        .collect();
    answers.sort_by_key(|answer| answer["id"].as_i64());
    answers
}

#[tokio::test]
async fn stdio_mcp_handles_handshake_and_proxies_all_eleven_tools_over_loopback() {
    let app = Router::new()
        .route(
            "/api/agents",
            get(
                |headers: gotcha::axum::http::HeaderMap, Query(q): Query<HashMap<String, String>>| async move {
                    assert_eq!(headers.get("authorization").and_then(|v| v.to_str().ok()), Some("Bearer rha1.test-token"));
                    assert_eq!(q.get("includeArchived").map(String::as_str), Some("true"));
                    Json(json!({
                        "self": { "ref": "acp/s1" },
                        "agents": [{ "ref": "claude/c1" }],
                        "total": 1,
                        "offset": 0,
                        "limit": 50,
                        "hasMore": false
                    }))
                },
            ),
        )
        .route(
            "/api/agents/send",
            post(|Json(body): Json<Value>| async move {
                assert_eq!(body["target"], "worker-a");
                assert_eq!(body["message"], "switch plan");
                assert_eq!(body["delivery"], "steer");
                assert_eq!(body["queuePosition"], "tail");
                assert_eq!(body["reason"], "updated spec");
                Json(json!({
                    "accepted": true,
                    "queued": false,
                    "deliveryStatus": "steered",
                    "qid": "q-123",
                    "target": "claude/c1",
                    "hop": 1
                }))
            }),
        )
        .route(
            "/api/agents/queue/cancel",
            post(|Json(body): Json<Value>| async move {
                assert_eq!(body["target"], "worker-a");
                assert_eq!(body["qid"], "q-999");
                assert_eq!(body["reason"], "obsolete");
                Json(json!({ "cancelled": true, "target": "claude/c1", "qid": "q-999" }))
            }),
        )
        .route(
            "/api/agents/transcript",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                assert_eq!(q.get("target").map(String::as_str), Some("worker-a"));
                Json(json!({ "target": "claude/c1", "queuedMessages": [], "items": [] }))
            }),
        )
        .route(
            "/api/agents/sessions",
            post(|Json(body): Json<Value>| async move {
                assert_eq!(body["cwd"], "/repo");
                assert_eq!(body["initialPrompt"], "do work");
                assert!(body.get("profile").is_none(), "the alias travels as `account`");
                // Absent, null and a name each arrive as they were sent.
                let account = match body.get("account") {
                    None => "absent".to_string(),
                    Some(Value::Null) => "null".to_string(),
                    Some(other) => other.as_str().expect("account is a string").to_string(),
                };
                Json(json!({ "ref": "claude/new-1", "id": "new-1", "duplicate": false, "sentAccount": account }))
            }),
        )
        .route(
            "/api/agents/accounts",
            get(|| async move {
                Json(json!({
                    "accounts": [{ "id": "56a10c00-5833-481a-8964-6c1ae60d0f75", "name": "Gateway", "provider": "claude" }],
                    "defaults": { "claude": { "id": null, "name": "local" } }
                }))
            }),
        )
        .route(
            "/api/agents/sessions/archive",
            post(|Json(body): Json<Value>| async move {
                assert_eq!(body["target"], "worker-a");
                assert_eq!(body["reason"], "task complete");
                assert_eq!(body["force"], true);
                Json(json!({ "archived": true, "target": "claude/c1", "force": true, "interrupted": true }))
            }),
        )
        .route(
            "/api/agents/sessions/unarchive",
            post(|Json(body): Json<Value>| async move {
                assert_eq!(body["target"], "claude/c1");
                assert_eq!(body["reason"], "reopen for follow-up");
                Json(json!({ "unarchived": true, "target": "claude/c1" }))
            }),
        )
        .route(
            "/api/agents/pending",
            get(|| async move { Json(json!({ "permissions": [], "questions": [], "total": 0 })) }),
        )
        .route(
            "/api/agents/permissions/answer",
            post(|Json(body): Json<Value>| async move {
                assert_eq!(body["decision"], "allow");
                assert_eq!(body["reason"], "safe test");
                Json(json!({ "target": "claude/c1", "answeredBy": "agent:boss (acp/s1)" }))
            }),
        )
        .route(
            "/api/agents/questions/answer",
            post(|Json(body): Json<Value>| async move {
                assert_eq!(body["response"], "Option A");
                assert_eq!(body["reason"], "user approved");
                Json(json!({ "target": "claude/c1", "answeredBy": "agent:boss (acp/s1)" }))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        let _ = gotcha::axum::serve(listener, app).await;
    });

    let inputs = [
        json!({"jsonrpc":"2.0","id":1,"method":"server/discover","params":{}}).to_string(),
        json!({"jsonrpc":"2.0","id":2,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}).to_string(),
        json!({"jsonrpc":"2.0","method":"notifications/initialized","params":{}}).to_string(),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/list","params":{}}).to_string(),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"list_agents","arguments":{"needsUser":true,"includeArchived":true,"limit":100}}}).to_string(),
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"send_message","arguments":{"target":"worker-a","message":"switch plan","delivery":"steer","queuePosition":"tail","reason":"updated spec"}}}).to_string(),
        json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"cancel_queued_message","arguments":{"target":"worker-a","qid":"q-999","reason":"obsolete"}}}).to_string(),
        json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"read_session","arguments":{"target":"worker-a"}}}).to_string(),
        json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"start_session","arguments":{"cwd":"/repo","initialPrompt":"do work"}}}).to_string(),
        json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"archive_session","arguments":{"target":"worker-a","reason":"task complete","force":true}}}).to_string(),
        json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"unarchive_session","arguments":{"target":"claude/c1","reason":"reopen for follow-up"}}}).to_string(),
        json!({"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"list_pending","arguments":{}}}).to_string(),
        json!({"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"answer_permission","arguments":{"target":"worker-a","requestId":"p1","decision":"allow","reason":"safe test"}}}).to_string(),
        json!({"jsonrpc":"2.0","id":13,"method":"tools/call","params":{"name":"answer_question","arguments":{"target":"worker-a","requestId":"q1","response":"Option A","reason":"user approved"}}}).to_string(),
        json!({"jsonrpc":"2.0","id":14,"method":"tools/call","params":{"name":"list_accounts","arguments":{}}}).to_string(),
        json!({"jsonrpc":"2.0","id":15,"method":"tools/call","params":{"name":"start_session","arguments":{"cwd":"/repo","initialPrompt":"do work","profile":"Gateway"}}}).to_string(),
        json!({"jsonrpc":"2.0","id":16,"method":"tools/call","params":{"name":"start_session","arguments":{"cwd":"/repo","initialPrompt":"do work","account":null}}}).to_string(),
    ];
    let joined = format!("{}\n", inputs.join("\n"));
    let lines = run_framed_lines(joined.as_bytes(), MAX_LINE_BYTES, &format!("http://{addr}")).await;
    server.abort();

    assert_eq!(lines.len(), 16, "notification produces no response");
    assert_eq!(lines[0]["id"], 1);
    assert_eq!(lines[1]["result"]["protocolVersion"], "2025-11-25");
    assert_eq!(lines[1]["result"]["serverInfo"]["name"], "droppen-agents");
    let tools = lines[2]["result"]["tools"].as_array().expect("tools array");
    assert_eq!(tools.len(), 13);
    let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    assert_eq!(
        names,
        vec![
            "list_agents",
            "send_message",
            "cancel_queued_message",
            "read_session",
            "start_session",
            "archive_session",
            "unarchive_session",
            "list_pending",
            "answer_permission",
            "answer_question",
            "list_accounts",
            "subscribe_status",
            "set_status_receipts",
        ]
    );
    let read_only_whitelist = ["list_agents", "read_session", "list_pending", "list_accounts"];
    for tool in tools {
        let name = tool["name"].as_str().expect("tool name");
        if read_only_whitelist.contains(&name) {
            assert_eq!(
                tool["annotations"],
                json!({
                    "readOnlyHint": true,
                    "destructiveHint": false,
                    "openWorldHint": false
                }),
                "whitelisted GET tool {name} must carry read-only annotations"
            );
        } else {
            assert!(
                tool.get("annotations").is_none(),
                "write tool {name} must NOT carry readOnlyHint annotations: {tool}"
            );
        }
    }
    // Verify list_agents exposes includeArchived, send_message exposes delivery, queuePosition & reason,
    // start_session exposes full New Session options, and archive_session exposes reason & force.
    assert!(tools[0]["inputSchema"]["properties"].get("includeArchived").is_some());
    let send_props = &tools[1]["inputSchema"]["properties"];
    assert!(send_props.get("delivery").is_some());
    assert_eq!(send_props["queuePosition"]["enum"], json!(["head", "tail"]));
    assert!(send_props.get("reason").is_some());
    // Loop protection is the pair's rate, and the tool says so.
    let send_description = tools[1]["description"].as_str().unwrap_or_default();
    assert!(send_description.contains("there is no hop limit"), "{send_description}");
    assert!(send_description.contains("six a minute per sender"), "{send_description}");
    let start_props = &tools[4]["inputSchema"]["properties"];
    assert!(start_props.get("permission").is_some());
    assert!(start_props.get("model").is_some());
    assert!(start_props.get("effort").is_some());
    assert!(start_props.get("account").is_some());
    let archive_props = &tools[5]["inputSchema"]["properties"];
    assert!(archive_props.get("reason").is_some());
    assert!(archive_props.get("force").is_some());
    let archive_desc = tools[5]["description"].as_str().unwrap_or_default();
    assert!(
        archive_desc.contains("forceKilled"),
        "archive_session tool description must document forceKilled: {archive_desc}"
    );
    // What a receipt is and how to answer it is said once, here, rather
    // than in every receipt.
    let described = |name: &str| {
        tools
            .iter()
            .find(|tool| tool["name"] == name)
            .and_then(|tool| tool["description"].as_str())
            .unwrap_or_default()
            .to_string()
    };
    let subscribe = described("subscribe_status");
    for needle in [
        "<status-receipt>",
        "not from the session",
        "answer the session itself",
        "loop_limit",
        "<last-line truncated>",
        "target '*'",
        "not turn_end",
        "does not stop it",
    ] {
        assert!(subscribe.contains(needle), "{needle}: {subscribe}");
    }
    assert!(described("set_status_receipts").contains("subscribe_status describes"));
    let start_description = |field: &str| start_props[field]["description"].as_str().unwrap_or_default().to_string();
    assert!(start_description("statusReceipts").contains("not from the session"));
    assert!(start_description("reportTo").contains("subscribe_status describes them"));

    for (offset, line) in lines[3..16].iter().enumerate() {
        let idx = offset + 3;
        assert_eq!(line["result"]["isError"], false, "line {idx}: {line}");
    }
    assert!(lines[3]["result"]["content"][0]["text"].as_str().unwrap().contains("claude/c1"));
    assert!(lines[4]["result"]["content"][0]["text"].as_str().unwrap().contains("steered"));
    assert!(lines[5]["result"]["content"][0]["text"].as_str().unwrap().contains("q-999"));
    assert!(lines[7]["result"]["content"][0]["text"].as_str().unwrap().contains("claude/new-1"));
    assert!(lines[8]["result"]["content"][0]["text"].as_str().unwrap().contains("\"archived\":true"));
    assert!(lines[9]["result"]["content"][0]["text"].as_str().unwrap().contains("\"unarchived\":true"));
    let text = |i: usize| lines[i]["result"]["content"][0]["text"].as_str().unwrap().to_string();
    assert!(text(7).contains(r#""sentAccount":"absent""#), "{}", text(7));
    assert!(text(13).contains("Gateway") && text(13).contains("defaults"), "{}", text(13));
    assert!(text(14).contains(r#""sentAccount":"Gateway""#), "{}", text(14));
    assert!(text(15).contains(r#""sentAccount":"null""#), "{}", text(15));
}

#[tokio::test]
async fn the_status_tools_proxy_their_arguments_and_start_session_carries_the_opt_out() {
    let app = Router::new()
        .route(
            "/api/agents/status/subscribe",
            post(|Json(body): Json<Value>| async move {
                if body["target"] == "*" {
                    assert_eq!(body["events"], json!(["waiting"]));
                    return Json(json!({ "target": "*", "events": ["waiting"], "reportTo": false }));
                }
                assert_eq!(body["target"], "worker-a");
                assert_eq!(body["events"], json!(["error", "exit"]));
                Json(json!({ "target": "claude/c1", "events": ["error", "exit"], "reportTo": true }))
            }),
        )
        .route(
            "/api/agents/status/receipts",
            post(|Json(body): Json<Value>| async move {
                assert_eq!(body, json!({ "enabled": false }));
                Json(json!({ "enabled": false }))
            }),
        )
        .route(
            "/api/agents/sessions",
            post(|Json(body): Json<Value>| async move {
                assert_eq!(body["statusReceipts"], false);
                Json(json!({ "ref": "claude/new-2", "id": "new-2", "duplicate": false }))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        let _ = gotcha::axum::serve(listener, app).await;
    });

    let inputs = [
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"subscribe_status","arguments":{"target":"worker-a","events":["error","exit"]}}}).to_string(),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"set_status_receipts","arguments":{"enabled":false}}}).to_string(),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"start_session","arguments":{"cwd":"/repo","initialPrompt":"do work","statusReceipts":false}}}).to_string(),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"subscribe_status","arguments":{"target":"*","events":["waiting"]}}}).to_string(),
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"subscribe_status","arguments":{"target":"worker-a"}}}).to_string(),
    ];
    let joined = format!("{}\n", inputs.join("\n"));
    let lines = run_framed_lines(joined.as_bytes(), MAX_LINE_BYTES, &format!("http://{addr}")).await;
    server.abort();

    assert_eq!(lines.len(), 5);
    for line in &lines[..4] {
        assert_eq!(line["result"]["isError"], false, "{line}");
    }
    assert!(lines[0]["result"]["content"][0]["text"].as_str().unwrap().contains("\"reportTo\":true"));
    assert!(lines[2]["result"]["content"][0]["text"].as_str().unwrap().contains("claude/new-2"));
    assert!(lines[3]["result"]["content"][0]["text"].as_str().unwrap().contains("\"target\":\"*\""));
    assert_eq!(lines[4]["result"]["isError"], true, "events is required: {}", lines[4]);
}

#[tokio::test]
async fn subscribe_status_mcp_tool_exposes_and_forwards_waiting_after_seconds() {
    let tools = tool_definitions();
    let sub_tool = tools.iter().find(|tool| tool.name == "subscribe_status").expect("subscribe_status tool");
    assert!(
        !sub_tool.description.contains("for several minutes"),
        "description updated: {}",
        sub_tool.description
    );
    assert!(
        sub_tool.description.contains("status_waiting_threshold_minutes"),
        "description names config key: {}",
        sub_tool.description
    );
    assert!(
        sub_tool.description.contains("already-open prompts"),
        "description documents open-prompt and late-subscriber rules: {}",
        sub_tool.description
    );
    assert!(
        sub_tool.description.contains("subscribe to '*' with waitingAfterSeconds"),
        "description documents keeping reportTo defaults via '*': {}",
        sub_tool.description
    );
    let wait_prop = &sub_tool.input_schema["properties"]["waitingAfterSeconds"];
    assert_eq!(wait_prop["type"], "integer");
    assert_eq!(wait_prop["minimum"], 10);
    assert_eq!(wait_prop["maximum"], 86400);
    assert!(
        wait_prop["description"]
            .as_str()
            .unwrap_or_default()
            .contains("status_waiting_threshold_minutes"),
        "param description names config key: {wait_prop}"
    );

    let app = Router::new().route(
        "/api/agents/status/subscribe",
        post(|Json(body): Json<Value>| async move {
            let secs = body["waitingAfterSeconds"].as_u64().expect("waitingAfterSeconds forwarded");
            Json(json!({
                "target": body["target"],
                "events": body["events"],
                "reportTo": false,
                "waitingAfterSeconds": secs,
            }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        let _ = gotcha::axum::serve(listener, app).await;
    });

    let inputs = [
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"subscribe_status","arguments":{"target":"worker-a","events":["waiting"],"waitingAfterSeconds":30}}}).to_string(),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"subscribe_status","arguments":{"target":"*","events":["waiting"],"waitingAfterSeconds":60}}}).to_string(),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"subscribe_status","arguments":{"target":"worker-a","events":["waiting"],"waitingAfterSeconds":12.5}}}).to_string(),
    ];
    let joined = format!("{}\n", inputs.join("\n"));
    let lines = run_framed_lines(joined.as_bytes(), MAX_LINE_BYTES, &format!("http://{addr}")).await;
    server.abort();

    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0]["result"]["isError"], false, "{}", lines[0]);
    assert!(lines[0]["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("\"waitingAfterSeconds\":30"));
    assert_eq!(lines[1]["result"]["isError"], false, "{}", lines[1]);
    assert!(lines[1]["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("\"waitingAfterSeconds\":60"));
    assert_eq!(lines[2]["result"]["isError"], true, "decimal rejected: {}", lines[2]);
}

#[tokio::test]
async fn jsonrpc_distinguishes_null_id_parse_errors_and_invalid_params() {
    let inputs = [
        json!({"jsonrpc":"2.0","method":"ping","params":{}}).to_string(),
        json!({"jsonrpc":"2.0","id":null,"method":"ping","params":{}}).to_string(),
        "{not valid json".to_string(),
        json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{}}).to_string(),
        json!({"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"list_agents","arguments":"bad"}}).to_string(),
        json!({"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"list_agents","arguments":{"limit":"ten"}}}).to_string(),
    ];
    let joined = format!("{}\n", inputs.join("\n"));
    let lines = run_framed_lines(joined.as_bytes(), MAX_LINE_BYTES, "http://127.0.0.1:1").await;

    assert_eq!(lines.len(), 5, "{lines:#?}");
    assert_eq!(lines[0]["id"], Value::Null);
    assert!(lines[0]["result"].is_object());

    assert_eq!(lines[1]["id"], Value::Null);
    assert_eq!(lines[1]["error"]["code"], -32700);

    assert_eq!(lines[2]["id"], 10);
    assert_eq!(lines[2]["error"]["code"], -32602);

    assert_eq!(lines[3]["id"], 11);
    assert_eq!(lines[3]["error"]["code"], -32602);

    assert_eq!(lines[4]["id"], 12);
    assert_eq!(lines[4]["result"]["isError"], true);
    assert!(lines[4]["result"]["content"][0]["text"].as_str().unwrap().contains("invalid arguments"));
}

#[tokio::test]
async fn oversized_stdin_line_returns_parse_error_and_drains_cleanly() {
    let oversized = format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"{}\"}}\n", "x".repeat(256));
    let valid = format!("{}\n", json!({"jsonrpc":"2.0","id":2,"method":"ping","params":{}}));
    let combined = format!("{oversized}{valid}");

    let lines = run_framed_lines(combined.as_bytes(), 128, "http://127.0.0.1:1").await;
    assert_eq!(lines.len(), 2, "{lines:#?}");
    assert_eq!(lines[0]["id"], Value::Null);
    assert_eq!(lines[0]["error"]["code"], -32700);
    assert_eq!(lines[1]["id"], 2);
    assert!(lines[1]["result"].is_object());
}

#[tokio::test]
async fn config_file_credentials_resolve_lazily_after_handshake() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cfg = dir.path().join("codex-lazy.json");
    let creds = Credentials::ConfigFile(cfg.clone());
    let client = http_client().expect("the client");

    let init = serde_json::to_value(dispatch(&client, &creds, json!(1), "initialize", json!({ "protocolVersion": "2025-06-18" })).await).unwrap();
    assert_eq!(init["result"]["serverInfo"]["name"], "droppen-agents");
    let list = serde_json::to_value(dispatch(&client, &creds, json!(2), "tools/list", json!({})).await).unwrap();
    assert_eq!(list["result"]["tools"].as_array().unwrap().len(), tool_definitions().len());

    let before =
        serde_json::to_value(dispatch(&client, &creds, json!(3), "tools/call", json!({ "name": "list_agents", "arguments": {} })).await).unwrap();
    assert_eq!(before["result"]["isError"], true);

    let app = Router::new().route(
        "/api/agents",
        get(|headers: gotcha::axum::http::HeaderMap| async move {
            assert_eq!(headers.get("authorization").and_then(|v| v.to_str().ok()), Some("Bearer rha1.lazy-token"));
            Json(json!({ "self": { "ref": "codex/t1" }, "agents": [], "total": 0, "offset": 0, "limit": 50, "hasMore": false }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        let _ = gotcha::axum::serve(listener, app).await;
    });

    droppen_base::fsutil::write_private(
        &cfg,
        &serde_json::to_vec(&json!({ "url": format!("http://{addr}"), "token": "rha1.lazy-token" })).unwrap(),
    )
    .expect("write private cfg");

    let after =
        serde_json::to_value(dispatch(&client, &creds, json!(4), "tools/call", json!({ "name": "list_agents", "arguments": {} })).await).unwrap();
    server.abort();
    assert_eq!(after["result"]["isError"], false);
    assert!(after["result"]["content"][0]["text"].as_str().unwrap().contains("codex/t1"));
}

#[test]
fn credentials_env_precedence_prefers_config_file_over_inline_vars() {
    let lookup_both = |key: &str| match key {
        AGENTS_CONFIG_ENV => Some(" /private/codex.json ".to_string()),
        AGENTS_URL_ENV => Some("http://127.0.0.1:4321/".to_string()),
        AGENTS_TOKEN_ENV => Some("rha1.inline".to_string()),
        _ => None,
    };
    assert_eq!(
        Credentials::from_lookup(lookup_both),
        Ok(Credentials::ConfigFile(PathBuf::from("/private/codex.json")))
    );

    let lookup_blank_cfg = |key: &str| match key {
        AGENTS_CONFIG_ENV => Some("   ".to_string()),
        AGENTS_URL_ENV => Some("http://127.0.0.1:4321/".to_string()),
        AGENTS_TOKEN_ENV => Some("rha1.inline".to_string()),
        _ => None,
    };
    assert_eq!(
        Credentials::from_lookup(lookup_blank_cfg),
        Ok(Credentials::Inline {
            base_url: "http://127.0.0.1:4321".to_string(),
            token: "rha1.inline".to_string(),
        })
    );

    assert!(Credentials::from_lookup(|_| None).is_err());
}

#[test]
fn credentials_config_loader_validates_permissions_size_json_and_error_kinds() {
    let dir = tempfile::tempdir().expect("tempdir");

    let missing = dir.path().join("not-ready.json");
    let err = Credentials::ConfigFile(missing.clone()).resolve().unwrap_err();
    assert_eq!(err, "session credentials not ready yet");
    assert!(!err.contains(&missing.display().to_string()), "must not expose path: {err}");

    let bad_json = dir.path().join("bad.json");
    droppen_base::fsutil::write_private(&bad_json, b"{not json").expect("write");
    let err = Credentials::ConfigFile(bad_json).resolve().unwrap_err();
    assert!(err.contains("invalid agent config file"), "{err}");

    let empty_fields = dir.path().join("empty.json");
    droppen_base::fsutil::write_private(&empty_fields, br#"{"url":"  ","token":""}"#).expect("write");
    let err = Credentials::ConfigFile(empty_fields).resolve().unwrap_err();
    assert!(err.contains("missing url or token"), "{err}");

    let huge = dir.path().join("huge.json");
    let big_payload = format!(
        r#"{{"url":"http://127.0.0.1:1","token":"{}"}}"#,
        "a".repeat(MAX_CONFIG_BYTES as usize + 128)
    );
    droppen_base::fsutil::write_private(&huge, big_payload.as_bytes()).expect("write");
    let err = Credentials::ConfigFile(huge).resolve().unwrap_err();
    assert!(err.contains("exceeds"), "{err}");

    let subdir = dir.path().join("a-dir");
    std::fs::create_dir(&subdir).expect("mkdir");
    let err = Credentials::ConfigFile(subdir.clone()).resolve().unwrap_err();
    assert!(!err.contains("not ready yet"), "directory is not NotFound: {err}");
    assert!(!err.contains(&subdir.display().to_string()), "must not expose path: {err}");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let loose = dir.path().join("loose.json");
        droppen_base::fsutil::write_private(&loose, br#"{"url":"http://127.0.0.1:1","token":"rha1.secret"}"#).expect("write");
        std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o644)).expect("chmod 644");
        let err = Credentials::ConfigFile(loose.clone()).resolve().unwrap_err();
        assert!(err.contains("readable by others"), "{err}");
        assert!(!err.contains(&loose.display().to_string()), "must not expose path: {err}");

        if unsafe { libc::geteuid() } != 0 {
            let unreadable = dir.path().join("unreadable.json");
            droppen_base::fsutil::write_private(&unreadable, br#"{"url":"http://127.0.0.1:1","token":"rha1.secret"}"#).expect("write");
            std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000)).expect("chmod 000");
            let err = Credentials::ConfigFile(unreadable.clone()).resolve().unwrap_err();
            assert!(err.contains("cannot open agent config file"), "{err}");
            assert!(!err.contains("not ready yet"), "{err}");
            assert!(!err.contains(&unreadable.display().to_string()), "must not expose path: {err}");
            let _ = std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o600));
        }
    }
}
