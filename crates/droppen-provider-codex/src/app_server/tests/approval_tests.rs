//! Unit and protocol-fixture tests for Codex granular MCP approval policy,
//! `mcpServer/elicitation/request` bridging, legacy fallback, and restart
//! reconciliation.

use super::approval::{
    approval_policy_for_permission, elicitation_result_for_reply, parse_mcp_approval_request,
    resolve_turn_approval_policy, CODEX_ALLOW, CODEX_ALLOW_SESSION, CODEX_DENY,
};
use super::fake_codex::{codex, fake_codex_registry};
use super::protocol::ApprovalPolicy;
use super::*;
use droppen_sessions::delivery::{PermissionOptionKind, PermissionState};
use serde_json::json;

fn setup_fake_codex(instance: &str) -> (
    droppen_base::process_env::ChildPathGuard,
    Arc<droppen_provider::ProviderRegistry>,
    tempfile::TempDir,
    PathBuf,
) {
    let home = tempfile::tempdir().expect("tempdir");
    let (guard, registry) = fake_codex_registry(home.path(), instance);
    let providers = codex_only(&registry);
    let work = home.path().join("work");
    std::fs::create_dir_all(&work).expect("work");
    (guard, providers, home, work)
}

fn sample_mcp_elicitation(rpc_id: Value, persist: Option<Value>) -> Value {
    let mut meta = serde_json::Map::new();
    meta.insert("codex_approval_kind".into(), json!("mcp_tool_call"));
    meta.insert("tool_name".into(), json!("send_message"));
    meta.insert("tool_params".into(), json!({"target": "claude/worker-1", "message": "hello"}));
    if let Some(persist) = persist {
        meta.insert("persist".into(), persist);
    }
    json!({
        "id": rpc_id,
        "method": "mcpServer/elicitation/request",
        "params": {
            "threadId": "test-thread",
            "turnId": "turn-1",
            "serverName": "droppen_agents",
            "mode": "form",
            "message": "Allow droppen_agents to call send_message?",
            "requestedSchema": {"type": "object", "properties": {}},
            "_meta": Value::Object(meta),
        }
    })
}

#[test]
fn approval_policy_uses_granular_for_sandboxed_modes_and_never_for_full_access() {
    let granular = ApprovalPolicy::mcp_only();
    assert_eq!(approval_policy_for_permission(Some("read-only"), false, true), granular);
    assert_eq!(approval_policy_for_permission(Some("auto"), false, true), granular);
    assert_eq!(approval_policy_for_permission(Some("workspace-write"), false, true), granular);
    assert_eq!(approval_policy_for_permission(None, false, true), granular);
    assert_eq!(approval_policy_for_permission(Some("full-access"), true, true), granular);

    assert_eq!(
        approval_policy_for_permission(Some("full-access"), false, true),
        ApprovalPolicy::Never
    );
    assert_eq!(
        approval_policy_for_permission(Some("danger-full-access"), false, true),
        ApprovalPolicy::Never
    );
    assert_eq!(
        approval_policy_for_permission(Some("bypass-all"), false, true),
        ApprovalPolicy::Never
    );

    // Legacy fallback disables granular across every mode.
    for perm in [None, Some("read-only"), Some("auto"), Some("workspace-write"), Some("full-access")] {
        assert_eq!(approval_policy_for_permission(perm, false, false), ApprovalPolicy::Never);
    }

    // Inheriting thread sandbox settings keeps full-access turns on "never".
    let full_settings = json!({"sandboxPolicy": {"type": "dangerFullAccess"}});
    let write_settings = json!({"sandboxPolicy": {"type": "workspaceWrite"}});
    assert_eq!(
        resolve_turn_approval_policy(true, &json!({"input": []}), &full_settings),
        ApprovalPolicy::Never
    );
    assert_eq!(
        resolve_turn_approval_policy(true, &json!({"input": []}), &write_settings),
        granular
    );
    assert_eq!(
        resolve_turn_approval_policy(
            true,
            &json!({"input": [], "sandboxPolicy": {"type": "workspaceWrite"}}),
            &full_settings
        ),
        granular
    );
    assert_eq!(
        resolve_turn_approval_policy(
            true,
            &json!({"input": [], "sandboxPolicy": {"type": "dangerFullAccess"}}),
            &write_settings
        ),
        ApprovalPolicy::Never
    );
}

#[test]
fn parse_mcp_approval_filters_strictly_and_never_offers_persist_always() {
    // Valid mcp_tool_call with persist=["session", "always"] offers ONLY Allow, Allow for this session, Deny.
    let req = sample_mcp_elicitation(json!(7), Some(json!(["session", "always"])));
    let parsed = parse_mcp_approval_request("run-1", "test-thread", &req, |s| s.replace("hello", "[REDACTED]"))
        .expect("mcp_tool_call accepted");
    assert_eq!(parsed.request_id, "codex:run-1:n:7");
    assert_eq!(parsed.rpc_id, json!(7));
    assert_eq!(parsed.server_name, "droppen_agents");
    assert_eq!(parsed.tool_name.as_deref(), Some("droppen_agents/send_message"));
    assert_eq!(parsed.title, "droppen_agents: send_message");
    assert_eq!(parsed.reason.as_deref(), Some("Allow droppen_agents to call send_message?"));
    assert!(parsed.input.as_deref().unwrap_or_default().contains("[REDACTED]"));
    let opt_ids: Vec<&str> = parsed.options.iter().map(|o| o.id.as_str()).collect();
    assert_eq!(opt_ids, vec![CODEX_ALLOW, CODEX_ALLOW_SESSION, CODEX_DENY]);
    assert_eq!(parsed.options[0].kind, PermissionOptionKind::AllowOnce);
    assert_eq!(parsed.options[1].kind, PermissionOptionKind::AllowAlways);
    assert_eq!(parsed.options[2].kind, PermissionOptionKind::RejectOnce);

    // persist="always" alone must NOT offer session persist or always persist.
    let always_only = sample_mcp_elicitation(json!("req-str"), Some(json!("always")));
    let parsed_always = parse_mcp_approval_request("run-1", "test-thread", &always_only, |s| s.to_owned())
        .expect("accepted without session option");
    assert_eq!(parsed_always.request_id, "codex:run-1:s:req-str");
    let opt_ids: Vec<&str> = parsed_always.options.iter().map(|o| o.id.as_str()).collect();
    assert_eq!(opt_ids, vec![CODEX_ALLOW, CODEX_DENY]);

    // Every reply variant emits ONLY accept, accept+persist="session", or decline — never persist="always".
    let (_, _, allow_res) = elicitation_result_for_reply(&parsed, PermissionReply::Select(CODEX_ALLOW.into())).unwrap();
    assert_eq!(allow_res, json!({"action": "accept", "content": {}}));

    let (_, _, sess_res) =
        elicitation_result_for_reply(&parsed, PermissionReply::Select(CODEX_ALLOW_SESSION.into())).unwrap();
    assert_eq!(
        sess_res,
        json!({"action": "accept", "content": {}, "_meta": {"persist": "session"}})
    );
    assert_ne!(sess_res.pointer("/_meta/persist").and_then(Value::as_str), Some("always"));

    let (_, _, deny_res) = elicitation_result_for_reply(&parsed, PermissionReply::Select(CODEX_DENY.into())).unwrap();
    assert_eq!(deny_res, json!({"action": "decline"}));

    let (_, _, cancel_res) = elicitation_result_for_reply(&parsed, PermissionReply::Cancel).unwrap();
    assert_eq!(cancel_res, json!({"action": "decline"}));

    // Rejects wrong kind, missing _meta, URL mode, non-empty form schema, wrong thread, and shell approvals.
    let mut non_approval = req.clone();
    non_approval["params"]["_meta"]["codex_approval_kind"] = json!("generic_form");
    assert!(parse_mcp_approval_request("run-1", "test-thread", &non_approval, |s| s.to_owned()).is_none());

    let mut missing_meta = req.clone();
    missing_meta["params"].as_object_mut().unwrap().remove("_meta");
    assert!(parse_mcp_approval_request("run-1", "test-thread", &missing_meta, |s| s.to_owned()).is_none());

    let mut url_mode = req.clone();
    url_mode["params"]["mode"] = json!("url");
    assert!(parse_mcp_approval_request("run-1", "test-thread", &url_mode, |s| s.to_owned()).is_none());

    let mut non_empty_schema = req.clone();
    non_empty_schema["params"]["requestedSchema"]["properties"] = json!({"token": {"type": "string"}});
    assert!(parse_mcp_approval_request("run-1", "test-thread", &non_empty_schema, |s| s.to_owned()).is_none());

    let mut wrong_thread = req.clone();
    wrong_thread["params"]["threadId"] = json!("other-thread");
    assert!(parse_mcp_approval_request("run-1", "test-thread", &wrong_thread, |s| s.to_owned()).is_none());

    let cmd_approval = json!({
        "id": 9,
        "method": "item/commandExecution/requestApproval",
        "params": {"threadId": "test-thread", "turnId": "turn-1", "command": "rm -rf /tmp/x"}
    });
    assert!(parse_mcp_approval_request("run-1", "test-thread", &cmd_approval, |s| s.to_owned()).is_none());
}

#[tokio::test]
async fn driver_bridges_mcp_approvals_and_rejects_non_mcp_requests() {
    let mut h = Harness::new().await;
    h.driver.state.active = Some("turn-1".into());

    // 1. Dangerous command approval must be rejected immediately with -32601, never opening a prompt.
    h.event(json!({
        "id": 11,
        "method": "item/commandExecution/requestApproval",
        "params": {"threadId": "test-thread", "turnId": "turn-1", "command": "rm -rf /"}
    }))
    .await;
    let rejected_cmd = h.request().await;
    assert_eq!(rejected_cmd["id"], json!(11));
    assert_eq!(rejected_cmd["error"]["code"], json!(-32601));
    assert!(h.driver.runs.host.permissions().pending_for("test-thread").is_empty());

    // 2. Non-mcp_tool_call elicitation must also be rejected with -32601.
    h.event(json!({
        "id": "elicit-form-1",
        "method": "mcpServer/elicitation/request",
        "params": {
            "threadId": "test-thread",
            "serverName": "some_mcp",
            "mode": "form",
            "message": "Enter your name",
            "requestedSchema": {"type": "object", "properties": {"name": {"type": "string"}}},
        }
    }))
    .await;
    let rejected_form = h.request().await;
    assert_eq!(rejected_form["id"], json!("elicit-form-1"));
    assert_eq!(rejected_form["error"]["code"], json!(-32601));
    assert!(h.driver.runs.host.permissions().pending_for("test-thread").is_empty());

    // 3. Valid mcp_tool_call elicitation opens a Droppen permission prompt and exposes ResidentState.permission.
    h.event(sample_mcp_elicitation(json!(42), Some(json!(["session", "always"])))).await;
    let pending = h.driver.runs.host.permissions().pending_for("test-thread");
    assert_eq!(pending.len(), 1);
    let req_id = pending[0].request_id.clone();
    assert_eq!(pending[0].title, "droppen_agents: send_message");
    assert_eq!(pending[0].tool_name.as_deref(), Some("droppen_agents/send_message"));
    assert!(h.driver.is_busy_for_idle());

    let (handle, _keep_rx) = h.handle();
    assert_eq!(handle.state().permission.as_deref(), Some(req_id.as_str()));

    // 4. Answering with allow_session writes accept + _meta.persist="session" with exact numeric id 42.
    let (tx, rx) = oneshot::channel();
    h.driver
        .command(Cmd::RespondPermission {
            request_id: req_id.clone(),
            reply: PermissionReply::Select(CODEX_ALLOW_SESSION.into()),
            by: Some("alice".into()),
            respond: tx,
        })
        .await
        .unwrap();
    let outcome = rx.await.unwrap();
    assert!(matches!(outcome, PermissionOutcome::Delivered(_)));
    let wire = h.request().await;
    assert_eq!(
        wire,
        json!({
            "id": 42,
            "result": {
                "action": "accept",
                "content": {},
                "_meta": {"persist": "session"}
            }
        })
    );
    assert!(h.driver.state.pending_permissions.is_empty());
    assert!(h.driver.runs.host.permissions().pending_for("test-thread").is_empty());
    assert_eq!(handle.state().permission, None);
}

#[tokio::test]
async fn driver_restart_reconciliation_preserves_pending_and_flushes_pre_crash_decisions() {
    // Case A: Pending approval survives Droppen restart (re-attached driver) and can be answered afterward.
    let mut h = Harness::new().await;
    h.driver.state.active = Some("turn-1".into());
    h.event(sample_mcp_elicitation(json!(100), Some(json!("session")))).await;
    let pending = h.driver.runs.host.permissions().pending_for("test-thread");
    assert_eq!(pending.len(), 1);
    let req_id = pending[0].request_id.clone();

    // Simulate restart adoption on the same state + DB.
    h.driver.approvals = super::approval::DriverApprovals::new(true);
    h.driver.maybe_reconcile_permissions().await;
    assert_eq!(h.driver.state.pending_permissions.len(), 1);
    assert_eq!(h.driver.runs.host.permissions().pending_for("test-thread").len(), 1);

    let (tx, rx) = oneshot::channel();
    h.driver
        .command(Cmd::RespondPermission {
            request_id: req_id.clone(),
            reply: PermissionReply::Select(CODEX_DENY.into()),
            by: Some("bob".into()),
            respond: tx,
        })
        .await
        .unwrap();
    assert!(matches!(rx.await.unwrap(), PermissionOutcome::Delivered(_)));
    assert_eq!(h.request().await, json!({"id": 100, "result": {"action": "decline"}}));

    // Case B: Decision committed to SQLite right before crash (before wire write) is flushed on attach.
    h.event(sample_mcp_elicitation(json!(101), Some(json!("session")))).await;
    let pending2 = h.driver.runs.host.permissions().pending_for("test-thread");
    assert_eq!(pending2.len(), 1);
    let req_id2 = pending2[0].request_id.clone();
    let stored_wire = json!({"id": 101, "result": {"action": "accept", "content": {}}});
    h.driver
        .runs
        .host
        .permissions()
        .resolve(
            &req_id2,
            PermissionState::Resolved,
            Some(CODEX_ALLOW),
            Some(&stored_wire),
            Some("alice"),
            droppen_provider::permissions::now_ms(),
        )
        .unwrap();

    h.driver.approvals = super::approval::DriverApprovals::new(true);
    h.driver.maybe_reconcile_permissions().await;
    assert_eq!(h.request().await, stored_wire);
    assert!(h.driver.state.pending_permissions.is_empty());

    // Case C: Dead app-server cancels stored pending permissions on codex_dead.
    h.event(sample_mcp_elicitation(json!(102), None)).await;
    assert_eq!(h.driver.runs.host.permissions().pending_for("test-thread").len(), 1);
    h.driver.runs.codex_dead(h.driver.record.clone());
    assert!(h.driver.runs.host.permissions().pending_for("test-thread").is_empty());
}

#[tokio::test]
async fn legacy_codex_rejecting_capabilities_or_granular_falls_back_to_never() {
    // 1. Legacy Codex rejecting `capabilities` on `initialize`.
    {
        let (_guard, providers, _home, work) = setup_fake_codex("codex-legacy-init");
        std::fs::write(work.join("init-reject-capabilities.txt"), "1").unwrap();
        let (id, _) = codex(&providers)
            .codex_deliver(
                providers.gate(),
                None,
                Some(work.to_str().unwrap()),
                "hello legacy init",
                &SendOptions {
                    permission: Some("workspace-write".into()),
                    ..Default::default()
                },
                None,
            )
            .await
            .expect("start succeeds after initialize fallback");
        let handle = codex(&providers).codex_handle(&id).expect("handle");
        for _ in 0..500 {
            if !handle.busy() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let lines: Vec<Value> = std::fs::read_to_string(work.join("codex-stdin.jsonl"))
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let inits: Vec<&Value> = lines.iter().filter(|v| v["method"] == "initialize").collect();
        assert_eq!(inits.len(), 2, "initialize retried once without capabilities: {lines:?}");
        assert_eq!(inits[0]["params"]["capabilities"]["experimentalApi"], json!(true));
        assert!(inits[1]["params"].get("capabilities").is_none());
        let thread_start = lines.iter().find(|v| v["method"] == "thread/start").unwrap();
        assert_eq!(thread_start["params"]["approvalPolicy"], json!("never"));
        let turn_start = lines.iter().find(|v| v["method"] == "turn/start").unwrap();
        assert_eq!(turn_start["params"]["approvalPolicy"], json!("never"));
        retire(&handle).await.unwrap();
    }

    // 2. Legacy Codex accepting `initialize` but rejecting `granular` on `thread/start`.
    {
        let (_guard, providers2, _home2, work2) = setup_fake_codex("codex-legacy-granular");
        std::fs::write(work2.join("reject-granular.txt"), "1").unwrap();
        let (id2, _) = codex(&providers2)
            .codex_deliver(
                providers2.gate(),
                None,
                Some(work2.to_str().unwrap()),
                "hello legacy granular",
                &SendOptions {
                    permission: Some("read-only".into()),
                    ..Default::default()
                },
                None,
            )
            .await
            .expect("start succeeds after granular fallback");
        let handle2 = codex(&providers2).codex_handle(&id2).expect("handle2");
        for _ in 0..500 {
            if !handle2.busy() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let lines2: Vec<Value> = std::fs::read_to_string(work2.join("codex-stdin.jsonl"))
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let starts: Vec<&Value> = lines2.iter().filter(|v| v["method"] == "thread/start").collect();
        assert_eq!(starts.len(), 2, "thread/start retried once with never: {lines2:?}");
        assert!(starts[0]["params"]["approvalPolicy"].is_object());
        assert_eq!(starts[1]["params"]["approvalPolicy"], json!("never"));
        let turn_start2 = lines2.iter().find(|v| v["method"] == "turn/start").unwrap();
        assert_eq!(turn_start2["params"]["approvalPolicy"], json!("never"));
        retire(&handle2).await.unwrap();
    }

    // 3. Full-access / bypass-all keeps approvalPolicy="never" without triggering granular.
    {
        let (_guard, providers3, _home3, work3) = setup_fake_codex("codex-full-access");
        let (id3, _) = codex(&providers3)
            .codex_deliver(
                providers3.gate(),
                None,
                Some(work3.to_str().unwrap()),
                "hello full access",
                &SendOptions {
                    permission: Some("full-access".into()),
                    ..Default::default()
                },
                None,
            )
            .await
            .expect("full-access start");
        let handle3 = codex(&providers3).codex_handle(&id3).expect("handle3");
        for _ in 0..500 {
            if !handle3.busy() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let lines3: Vec<Value> = std::fs::read_to_string(work3.join("codex-stdin.jsonl"))
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let thread_start3 = lines3.iter().find(|v| v["method"] == "thread/start").unwrap();
        assert_eq!(thread_start3["params"]["approvalPolicy"], json!("never"));
        let turn_start3 = lines3.iter().find(|v| v["method"] == "turn/start").unwrap();
        assert_eq!(turn_start3["params"]["approvalPolicy"], json!("never"));
        assert_eq!(turn_start3["params"]["sandboxPolicy"]["type"], json!("dangerFullAccess"));
        retire(&handle3).await.unwrap();
    }
}
