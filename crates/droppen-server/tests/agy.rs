//! End-to-end HTTP integration tests for the first-class Antigravity (`agy`) provider.
//!
//! Kept in its own integration test binary because it installs a fake `agy`
//! executable via `droppen_base::process_env::set_child_path`.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use droppen_base::process_env::set_child_path;
use serde_json::{json, Value};

mod support;

use support::common::TestServer;

/// Write a fake `agy` CLI handling `agy usage --json` and `agy acp ...`.
fn install_fake_agy(bin_dir: &Path, limit_marker: Option<&str>) -> PathBuf {
    let marker_py = match limit_marker {
        Some(m) => serde_json::to_string(m).expect("marker json"),
        None => "None".to_string(),
    };
    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, sys

LIMIT_MARKER = {marker_py}
args = sys.argv[1:]

if args and args[0] == "usage":
    payload = {{
        "status": "SUCCESS",
        "command": {{
            "name": "usage",
            "data": {{
                "groups": [
                    {{
                        "name": "Gemini Models",
                        "buckets": [
                            {{"id": "gemini-5h", "window": "5h", "remaining_fraction": 0.80, "reset_time": "2030-01-01T05:00:00Z"}}
                        ]
                    }}
                ]
            }}
        }}
    }}
    sys.stdout.write(json.dumps(payload) + "\n")
    sys.exit(0)

if args and args[0] == "acp":
    gemini_dir = ""
    if "--gemini-dir" in args:
        idx = args.index("--gemini-dir")
        if idx + 1 < len(args):
            gemini_dir = args[idx + 1]
    counter = 0
    for raw in sys.stdin:
        raw = raw.strip()
        if not raw:
            continue
        msg = json.loads(raw)
        method = msg.get("method")
        req_id = msg.get("id")
        if method == "initialize":
            resp = {{"jsonrpc": "2.0", "id": req_id, "result": {{"protocolVersion": 1, "agentCapabilities": {{"loadSession": True}}}}}}
            sys.stdout.write(json.dumps(resp) + "\n")
            sys.stdout.flush()
        elif method == "session/new":
            counter += 1
            sid = f"agy-int-{{os.getpid()}}-{{counter}}"
            resp = {{
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {{
                    "sessionId": sid,
                    "configOptions": [
                        {{
                            "id": "model",
                            "name": "Model",
                            "category": "model",
                            "type": "select",
                            "currentValue": "gemini-2.5-pro",
                            "options": [
                                {{"value": "gemini-2.5-pro", "name": "Gemini 2.5 Pro"}},
                                {{"value": "claude-sonnet-4-6", "name": "Claude Sonnet 4.6"}}
                            ]
                        }}
                    ],
                    "models": {{
                        "currentModelId": "gemini-2.5-pro",
                        "availableModels": [
                            {{"modelId": "gemini-2.5-pro", "name": "Gemini 2.5 Pro"}},
                            {{"modelId": "claude-sonnet-4-6", "name": "Claude Sonnet 4.6"}}
                        ]
                    }},
                    "modes": {{
                        "currentModeId": "auto",
                        "availableModes": [
                            {{"id": "auto", "name": "Auto"}},
                            {{"id": "plan", "name": "Plan"}}
                        ]
                    }}
                }}
            }}
            sys.stdout.write(json.dumps(resp) + "\n")
            sys.stdout.flush()
        elif method == "session/prompt":
            params = msg.get("params", {{}})
            sid = params.get("sessionId", "")
            text = "".join(b.get("text", "") for b in params.get("prompt", []) if isinstance(b, dict) and b.get("type") == "text")
            if LIMIT_MARKER and LIMIT_MARKER in gemini_dir:
                err = {{
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": {{
                        "code": -32000,
                        "message": "You have exhausted your capacity on this model. Your quota will reset after 1h 30m."
                    }}
                }}
                sys.stdout.write(json.dumps(err) + "\n")
                sys.stdout.flush()
            else:
                notif = {{
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {{
                        "sessionId": sid,
                        "update": {{
                            "sessionUpdate": "agent_message_chunk",
                            "content": {{"type": "text", "text": f"echo: {{text}}"}}
                        }}
                    }}
                }}
                sys.stdout.write(json.dumps(notif) + "\n")
                sys.stdout.write(json.dumps({{"jsonrpc": "2.0", "id": req_id, "result": {{"stopReason": "end_turn"}}}}) + "\n")
                sys.stdout.flush()
        elif method in ("session/load", "session/close", "session/cancel"):
            if req_id is not None:
                sys.stdout.write(json.dumps({{"jsonrpc": "2.0", "id": req_id, "result": {{}}}}) + "\n")
                sys.stdout.flush()
    sys.exit(0)

sys.exit(2)
"#
    );
    let agy_bin = bin_dir.join("agy");
    std::fs::write(&agy_bin, script).expect("write fake agy");
    std::fs::set_permissions(&agy_bin, std::fs::Permissions::from_mode(0o755)).expect("chmod agy");
    agy_bin
}

struct ChildPathReset;
impl Drop for ChildPathReset {
    fn drop(&mut self) {
        set_child_path(None);
    }
}

#[tokio::test]
async fn agy_end_to_end_verify_models_rotate_followup_and_archive() {
    let home = tempfile::tempdir().expect("tempdir");
    let bin = home.path().join("bin");
    let workdir = home.path().join("work");
    std::fs::create_dir_all(&bin).expect("bin dir");
    std::fs::create_dir_all(&workdir).expect("work dir");

    let server = TestServer::start_at(home.path(), None).await;

    // 1. Create two Antigravity native_login accounts.
    let (st_a, body_a) = server
        .json(
            "POST",
            "/api/accounts",
            &json!({"label": "AGY A", "provider": "agy", "kind": "native_login"}),
        )
        .await;
    assert_eq!(st_a, 201, "create AGY A: {body_a}");
    let acct_a = serde_json::from_str::<Value>(&body_a).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (st_b, body_b) = server
        .json(
            "POST",
            "/api/accounts",
            &json!({"label": "AGY B", "provider": "agy", "kind": "native_login"}),
        )
        .await;
    assert_eq!(st_b, 201, "create AGY B: {body_b}");
    let _acct_b = serde_json::from_str::<Value>(&body_b).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Install fake `agy` that rate-limits account A and succeeds on account B.
    install_fake_agy(&bin, Some(&acct_a));
    set_child_path(Some(format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    )));
    let _reset = ChildPathReset;

    // 2. Verify account A populates quota windows.
    let (st_v, body_v) = server
        .json("POST", &format!("/api/accounts/{acct_a}/agy-verify"), &json!({}))
        .await;
    assert_eq!(st_v, 200, "verify AGY A: {body_v}");
    let verify_json: Value = serde_json::from_str(&body_v).unwrap();
    assert_eq!(verify_json["loggedIn"], json!(true));

    // 3. List models for `source=agy`.
    let models = server.get_json("/api/models?source=agy").await;
    let model_ids: Vec<&str> = models["models"]
        .as_array()
        .expect("models array")
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert_eq!(model_ids, vec!["gemini-2.5-pro", "claude-sonnet-4-6"]);

    // 4. Start a new AGY session pinned initially to account A -> auto-rotates to B.
    let (st_new, body_new) = server
        .json(
            "POST",
            "/api/sessions/new",
            &json!({
                "source": "agy",
                "cwd": workdir,
                "text": "hello antigravity",
                "accountId": acct_a,
                "model": "gemini-2.5-pro"
            }),
        )
        .await;
    assert_eq!(st_new, 200, "start AGY session: {body_new}");
    let session_id = serde_json::from_str::<Value>(&body_new).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Wait for rotated turn to complete and appear in transcript.
    let mut detail = Value::Null;
    for _ in 0..250 {
        detail = server.get_json(&format!("/api/sessions/agy/{session_id}")).await;
        if detail["injection"]["state"] == "ok"
            && detail["items"]
                .as_array()
                .is_some_and(|items| items.iter().any(|i| i["text"].as_str().unwrap_or("").contains("echo: hello antigravity")))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(detail["injection"]["state"], json!("ok"), "detail: {detail}");

    // 5. Session appears in GET /api/sessions list.
    let sessions = server.get_json("/api/sessions").await;
    assert!(
        sessions["sessions"]
            .as_array()
            .expect("sessions")
            .iter()
            .any(|s| s["source"] == "agy" && s["id"] == session_id),
        "AGY session should be listed"
    );

    // 6. Send follow-up message and verify reply arrives.
    let (st_msg, body_msg) = server
        .json(
            "POST",
            &format!("/api/sessions/agy/{session_id}/message"),
            &json!({"text": "follow up prompt"}),
        )
        .await;
    assert_eq!(st_msg, 200, "follow-up: {body_msg}");

    // Wait for follow-up turn reply to land in transcript.
    let mut got_followup = false;
    for _ in 0..250 {
        let detail = server.get_json(&format!("/api/sessions/agy/{session_id}")).await;
        if detail["injection"]["state"] == "ok"
            && detail["items"]
                .as_array()
                .is_some_and(|items| items.iter().any(|i| i["text"].as_str().unwrap_or("").contains("echo: follow up prompt")))
        {
            got_followup = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(got_followup, "follow-up reply must appear in AGY session transcript");

    // 7. Archive the AGY session via HTTP API.
    let (st_arch, body_arch) = server
        .json("POST", &format!("/api/sessions/agy/{session_id}/archive"), &json!({}))
        .await;
    assert_eq!(st_arch, 200, "archive AGY session: {body_arch}");

    let after_archive = server.get_json("/api/sessions").await;
    assert!(
        !after_archive["sessions"]
            .as_array()
            .expect("sessions")
            .iter()
            .any(|s| s["source"] == "agy" && s["id"] == session_id),
        "archived AGY session should no longer be in active list"
    );
}
