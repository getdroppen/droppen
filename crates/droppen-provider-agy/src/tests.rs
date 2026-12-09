//! End-to-end tests for the Antigravity (`agy`) provider using a fake `agy` CLI script.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use droppen_accounts::login::Logins;
use droppen_accounts::login_terminal::UsageLogins;
use droppen_accounts::quota::QuotaCache;
use droppen_accounts::store::{AccountProvider, AccountsStore, Credential};
use droppen_acp::client::IncomingPermission;
use droppen_acp::permissions::PermissionQueue;
use droppen_acp::protocol::{PermissionOptionKindWire, PermissionOptionWire, RequestPermissionParams, ToolCallUpdate, ToolKind};
use droppen_acp::transcript::read_latest_header;
use droppen_base::process_env::set_child_path;
use droppen_http::extract::ApiPath;
use droppen_instance::instance::InstanceDirs;
use droppen_instance::paths::Paths;
use droppen_provider::models::ModelsQuery;
use droppen_provider::{
    AccountChoice, InjectionRegistry, PermissionOutcome, PermissionReply, Provider, ProviderRegistry, SendOptions, SendTo, StartAt,
};
use droppen_sessions::account::LimitClass;
use droppen_sessions::{InjectionRunState, Source};
use gotcha::State;

use crate::auth_login::{start_agy_login, verify_agy_login, AgyLoginState};
use crate::login::AgyLogin;
use crate::sessions::store as agy_store;
use crate::Agy;

/// Serialize tests that override the process-global child `PATH`.
static CHILD_PATH_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct ChildPathGuard;
impl ChildPathGuard {
    fn set(path: String) -> Self {
        set_child_path(Some(path));
        Self
    }
}
impl Drop for ChildPathGuard {
    fn drop(&mut self) {
        set_child_path(None);
    }
}

/// Write a fake `agy` executable into `bin_dir` that handles both:
/// - `agy usage --json` (returning per-HOME quota JSON)
/// - `agy acp ...` (minimal JSON-RPC 2.0 ACP server supporting `initialize`,
///   `session/new`, `session/prompt`, and simulating a rate limit on a
///   configured `--gemini-dir` marker)
fn install_fake_agy(bin_dir: &Path, log_file: &Path, limit_marker: Option<&str>) -> PathBuf {
    let log_json = serde_json::to_string(&log_file.display().to_string()).expect("log path json");
    let marker_py = match limit_marker {
        Some(m) => serde_json::to_string(m).expect("marker json"),
        None => "None".to_string(),
    };
    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, sys

LOG_FILE = {log_json}
LIMIT_MARKER = {marker_py}

def log(entry):
    with open(LOG_FILE, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(entry) + "\n")

args = sys.argv[1:]
if args and args[0] == "usage":
    home = os.environ.get("HOME", "")
    forced = os.environ.get("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "")
    log({{"cmd": "usage", "home": home, "forced": forced}})
    payload = {{
        "status": "SUCCESS",
        "command": {{
            "name": "usage",
            "data": {{
                "groups": [
                    {{
                        "name": "Gemini Models",
                        "buckets": [
                            {{"id": "gemini-5h", "window": "5h", "remaining_fraction": 0.72, "reset_time": "2030-01-01T05:00:00Z"}},
                            {{"id": "gemini-weekly", "window": "weekly", "remaining_fraction": 0.85, "reset_time": "2030-01-07T00:00:00Z"}}
                        ]
                    }},
                    {{
                        "name": "Claude and GPT models",
                        "buckets": [
                            {{"id": "3p-5h", "window": "5h", "remaining_fraction": 0.60, "reset_time": "2030-01-01T05:00:00Z"}},
                            {{"id": "3p-weekly", "window": "weekly", "remaining_fraction": 0.90, "reset_time": "2030-01-07T00:00:00Z"}}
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
    log({{
        "cmd": "acp",
        "args": args,
        "gemini_dir": gemini_dir,
        "home": os.environ.get("HOME", ""),
    }})
    session_counter = 0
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
            session_counter += 1
            sid = f"agy-sess-{{os.getpid()}}-{{session_counter}}"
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
                        }},
                        {{
                            "id": "thought_level",
                            "name": "Thinking",
                            "category": "thought_level",
                            "type": "select",
                            "currentValue": "medium",
                            "options": [
                                {{"value": "low", "name": "Low"}},
                                {{"value": "medium", "name": "Medium"}},
                                {{"value": "high", "name": "High"}}
                            ]
                        }}
                    ],
                    "models": {{
                        "currentModelId": "gemini-2.5-pro",
                        "availableModels": [
                            {{"modelId": "gemini-2.5-pro-low", "name": "Gemini 2.5 Pro Low"}},
                            {{"modelId": "gemini-2.5-pro-high", "name": "Gemini 2.5 Pro High"}},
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
            prompt_text = ""
            for block in params.get("prompt", []):
                if isinstance(block, dict) and block.get("type") == "text":
                    prompt_text += block.get("text", "")
            log({{"cmd": "prompt", "gemini_dir": gemini_dir, "sid": sid, "text": prompt_text}})
            if LIMIT_MARKER and LIMIT_MARKER in gemini_dir:
                err = {{
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": {{
                        "code": -32000,
                        "message": "You have exhausted your capacity on this model. Your quota will reset after 2h 15m."
                    }}
                }}
                sys.stdout.write(json.dumps(err) + "\n")
                sys.stdout.flush()
            else:
                if "ASK_PERM" in prompt_text:
                    perm_req = {{
                        "jsonrpc": "2.0",
                        "id": "perm-1",
                        "method": "session/request_permission",
                        "params": {{
                            "sessionId": sid,
                            "toolCall": {{
                                "toolCallId": "tc-1",
                                "title": "Run shell check",
                                "kind": "execute",
                                "rawInput": {{"cmd": "echo ok"}}
                            }},
                            "options": [
                                {{"optionId": "allow_once", "name": "Allow once", "kind": "allow_once"}},
                                {{"optionId": "reject_once", "name": "Reject", "kind": "reject_once"}}
                            ]
                        }}
                    }}
                    sys.stdout.write(json.dumps(perm_req) + "\n")
                    sys.stdout.flush()
                    perm_reply_line = sys.stdin.readline().strip()
                    perm_reply = json.loads(perm_reply_line) if perm_reply_line else {{}}
                    outcome = perm_reply.get("result", {{}}).get("outcome", {{}})
                    log({{"cmd": "perm_outcome", "outcome": outcome}})
                notif = {{
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {{
                        "sessionId": sid,
                        "update": {{
                            "sessionUpdate": "agent_message_chunk",
                            "content": {{"type": "text", "text": f"reply from {{os.path.basename(os.path.dirname(gemini_dir)) or 'local'}}"}}
                        }}
                    }}
                }}
                sys.stdout.write(json.dumps(notif) + "\n")
                resp = {{"jsonrpc": "2.0", "id": req_id, "result": {{"stopReason": "end_turn"}}}}
                sys.stdout.write(json.dumps(resp) + "\n")
                sys.stdout.flush()
        elif method == "session/load":
            resp = {{"jsonrpc": "2.0", "id": req_id, "result": {{}}}}
            sys.stdout.write(json.dumps(resp) + "\n")
            sys.stdout.flush()
        elif method in ("session/close", "session/cancel"):
            if req_id is not None:
                sys.stdout.write(json.dumps({{"jsonrpc": "2.0", "id": req_id, "result": {{}}}}) + "\n")
                sys.stdout.flush()
    sys.exit(0)

sys.exit(2)
"#,
    );
    let agy_bin = bin_dir.join("agy");
    std::fs::write(&agy_bin, script).expect("write fake agy");
    std::fs::set_permissions(&agy_bin, std::fs::Permissions::from_mode(0o755)).expect("chmod agy");
    agy_bin
}

fn setup_agy_providers(home: &Path) -> (Arc<Paths>, Arc<AccountsStore>, Arc<ProviderRegistry>) {
    let paths = Arc::new(Paths::new(home.to_path_buf()));
    let dirs = InstanceDirs::new(&paths.data_dir(), "agy-test").expect("valid instance");
    dirs.create().expect("dirs");
    let logins = Logins {
        agy: Arc::new(AgyLogin),
        ..Logins::stand_ins()
    };
    let accounts = Arc::new(AccountsStore::new(paths.clone(), logins.clone()));
    let quota = Arc::new(QuotaCache::new(paths.clone(), logins));
    let decoration = droppen_provider::testing::no_decoration();
    let injections = InjectionRegistry::new(paths.clone(), &dirs, accounts.clone(), quota, decoration);
    let providers = ProviderRegistry::new(injections, |reg, inj| {
        reg.register(Arc::new(Agy::new(inj.clone())));
    });
    (paths, accounts, providers)
}

#[tokio::test]
async fn agy_quota_probe_uses_isolated_home_and_parses_windows() {
    let _lock = CHILD_PATH_LOCK.lock().await;
    let home = tempfile::tempdir().expect("tempdir");
    let bin = home.path().join("bin");
    std::fs::create_dir_all(&bin).expect("bin");
    let log = home.path().join("agy-log.jsonl");
    install_fake_agy(&bin, &log, None);
    let path_env = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
    let _path_guard = ChildPathGuard::set(path_env);

    let paths = Paths::new(home.path().to_path_buf());
    let acct_home = home.path().join("acct-a");
    std::fs::create_dir_all(&acct_home).expect("acct home");
    let roots = droppen_accounts::quota::ProbeRoots::of(&paths);
    let reading = crate::quota::probe_agy_usage(&roots, Some(&acct_home)).await;
    assert_eq!(reading.error, None, "quota probe succeeded: {reading:?}");
    assert_eq!(reading.windows.len(), 4);
    assert_eq!(reading.windows[0].label, "5h (Gemini)");
    assert!((reading.windows[0].remaining_percent - 72.0).abs() < 0.1);
    assert_eq!(reading.windows[2].label, "5h (Claude & GPT)");
    assert!((reading.windows[2].remaining_percent - 60.0).abs() < 0.1);

    let entries: Vec<serde_json::Value> = std::fs::read_to_string(&log)
        .expect("log")
        .lines()
        .map(|l| serde_json::from_str(l).expect("json"))
        .collect();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["cmd"], "usage");
    assert_eq!(entries[0]["home"], acct_home.display().to_string());
    assert_eq!(entries[0]["forced"], "1");
}

#[tokio::test]
async fn agy_starts_with_gemini_dir_without_overriding_home_and_rotates_on_rate_limit() {
    let _lock = CHILD_PATH_LOCK.lock().await;
    let home = tempfile::tempdir().expect("tempdir");
    let bin = home.path().join("bin");
    let work = home.path().join("work");
    std::fs::create_dir_all(&bin).expect("bin");
    std::fs::create_dir_all(&work).expect("work");
    let log = home.path().join("agy-log.jsonl");

    let (paths, accounts, providers) = setup_agy_providers(home.path());
    let acct_a = accounts
        .create("Account A", AccountProvider::Agy, Credential::NativeLogin)
        .await
        .expect("create account A");
    let acct_b = accounts
        .create("Account B", AccountProvider::Agy, Credential::NativeLogin)
        .await
        .expect("create account B");
    assert!(acct_a.rotation, "AGY native_login joins auto-rotation pool by default");
    assert!(acct_b.rotation, "AGY native_login joins auto-rotation pool by default");

    // Simulate Account A hitting a capacity limit while Account B succeeds.
    install_fake_agy(&bin, &log, Some(&acct_a.id));
    let path_env = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
    let _path_guard = ChildPathGuard::set(path_env);

    let opts = SendOptions {
        account: AccountChoice::Account(acct_a.id.clone()),
        model: Some("gemini-2.5-pro".to_string()),
        ..SendOptions::default()
    };
    let work_str = work.to_string_lossy().into_owned();
    let agy = providers.provider::<Agy>().expect("agy provider");
    let session_id = agy
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: &work_str,
                text: "refactor the parser",
                options: &opts,
            },
        )
        .await
        .expect("started session");

    // Wait for the turn to rotate from A to B and complete cleanly.
    let mut final_state = None;
    for _ in 0..300 {
        if let Some(inj) = providers.injection_for(Source::Agy, &session_id) {
            if inj.state != InjectionRunState::Running {
                final_state = Some(inj);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let inj = final_state.expect("turn finished after rotation");
    assert_eq!(inj.state, InjectionRunState::Ok, "rotated turn succeeded: {inj:?}");

    // Verify session was rebound to Account B and Account A is now resting.
    assert_eq!(
        accounts.session_account_id_for(&session_id, AccountProvider::Agy).await.as_deref(),
        Some(acct_b.id.as_str()),
        "session rebound to Account B after rotation"
    );
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_millis() as i64;
    let rests_a = accounts.limit_log().active_for(&acct_a.id, now_ms);
    assert!(!rests_a.is_empty(), "Account A should be resting after hitting its limit");

    // Verify transcript recorded a SessionSwitch and both processes kept real $HOME.
    let transcript_path = agy_store(&paths).locate_flat(&session_id).await.expect("transcript exists");
    let raw = std::fs::read_to_string(&transcript_path).expect("read transcript");
    let switch_row = raw
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|v| v.get("type").and_then(|t| t.as_str()) == Some("session_switch"));
    let switch_row = switch_row.expect("transcript must record session_switch after mid-session rotation");
    let switched_agent_sid = switch_row["agentSessionId"].as_str().expect("switched agentSessionId");
    let latest = read_latest_header(&transcript_path).await.expect("latest header");
    assert_eq!(latest.agent_session_id.as_deref(), Some(switched_agent_sid));

    let log_entries: Vec<serde_json::Value> = std::fs::read_to_string(&log)
        .expect("log")
        .lines()
        .map(|l| serde_json::from_str(l).expect("json"))
        .collect();
    let acp_spawns: Vec<&serde_json::Value> = log_entries.iter().filter(|e| e["cmd"] == "acp").collect();
    assert_eq!(acp_spawns.len(), 2, "spawned A then rotated to B: {acp_spawns:?}");
    assert!(acp_spawns[0]["gemini_dir"].as_str().unwrap_or("").contains(&acct_a.id));
    assert!(acp_spawns[1]["gemini_dir"].as_str().unwrap_or("").contains(&acct_b.id));
    // Critically: neither `agy acp` spawn overrides $HOME to the account directory!
    let expected_home = std::env::var("HOME").ok();
    for spawn in &acp_spawns {
        let spawn_home = spawn["home"].as_str();
        assert_eq!(
            spawn_home,
            expected_home.as_deref(),
            "agy acp must keep real user HOME while isolating via --gemini-dir"
        );
        assert!(!spawn_home.unwrap_or("").contains(&acct_a.id));
        assert!(!spawn_home.unwrap_or("").contains(&acct_b.id));
    }

    // Cleanly shut down the live driver.
    if let Some(provider) = providers.provider::<Agy>() {
        if let Some(handle) = provider.agy_runs().handle_for_test(&session_id) {
            handle.shutdown().await;
        }
    }
}

#[tokio::test]
async fn agy_models_discovers_models_and_checks_permissions() {
    let _lock = CHILD_PATH_LOCK.lock().await;
    let home = tempfile::tempdir().expect("tempdir");
    let bin = home.path().join("bin");
    std::fs::create_dir_all(&bin).expect("bin");
    let log = home.path().join("agy-log.jsonl");
    install_fake_agy(&bin, &log, None);
    let _path_guard = ChildPathGuard::set(format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default()));

    let (_paths, _accounts, providers) = setup_agy_providers(home.path());
    let agy = providers.provider::<Agy>().expect("agy provider");
    let models = agy.models();
    assert!(models.permission_is_known("auto"));
    assert!(models.permission_is_known("plan"));
    assert!(models.permission_is_known("turbo"));
    assert!(!models.permission_is_known("bogus-mode"));

    let query = ModelsQuery {
        source: Source::Agy,
        account_id: None,
        acp_agent: None,
    };
    let list = models.list(&query).await.expect("list models");
    let ids = models.ids(None).await;
    assert_eq!(ids, vec!["gemini-2.5-pro", "claude-sonnet-4-6"]);
    assert_eq!(list.default_permission.0.as_deref(), Some("auto"));
}

#[tokio::test]
async fn agy_permission_queue_validates_options_and_cancels() {
    let home = tempfile::tempdir().expect("tempdir");
    let (_paths, _accounts, providers) = setup_agy_providers(home.path());
    let host = &providers.injections().host;
    let mut queue = PermissionQueue::default();
    let sid = "11111111-2222-3333-4444-555555555555";

    // Empty-option permission prompt is immediately cancelled on the wire.
    let (tx0, rx0) = tokio::sync::oneshot::channel();
    let queued_empty = queue.open(
        host,
        Source::Agy,
        sid,
        IncomingPermission {
            params: RequestPermissionParams {
                session_id: "a1".into(),
                tool_call: None,
                options: vec![],
            },
            reply: tx0,
        },
        |s| s.to_string(),
    );
    assert!(!queued_empty);
    assert!(matches!(
        rx0.await.unwrap(),
        agent_client_protocol_schema::v1::RequestPermissionOutcome::Cancelled
    ));

    // Valid prompt queues, rejects unknown / allow-as-deny, then accepts valid select.
    let (tx1, rx1) = tokio::sync::oneshot::channel();
    let queued = queue.open(
        host,
        Source::Agy,
        sid,
        IncomingPermission {
            params: RequestPermissionParams {
                session_id: "a1".into(),
                tool_call: Some(ToolCallUpdate {
                    tool_call_id: "tc-1".into(),
                    status: None,
                    title: Some("Run cargo test".into()),
                    kind: Some(ToolKind::Execute),
                    raw_input: Some(serde_json::json!({"cmd": "cargo test"})),
                    content: None,
                    raw_output: None,
                    meta: None,
                }),
                options: vec![
                    PermissionOptionWire {
                        option_id: "allow_once".into(),
                        name: "Allow once".into(),
                        kind: PermissionOptionKindWire::AllowOnce,
                    },
                    PermissionOptionWire {
                        option_id: "reject_once".into(),
                        name: "Reject".into(),
                        kind: PermissionOptionKindWire::RejectOnce,
                    },
                ],
            },
            reply: tx1,
        },
        |s| s.to_string(),
    );
    assert!(queued);
    let req_id = queue.front_id().expect("front id");

    let (unknown, changed) = queue.resolve(host, "missing", PermissionReply::Cancel, None);
    assert!(matches!(unknown, PermissionOutcome::Unknown));
    assert!(!changed);

    let (invalid_opt, changed) = queue.resolve(host, &req_id, PermissionReply::Select("nope".into()), None);
    assert!(matches!(invalid_opt, PermissionOutcome::Invalid(_)));
    assert!(!changed);

    let (bad_deny, changed) = queue.resolve(
        host,
        &req_id,
        PermissionReply::DenyWithReason {
            option_id: Some("allow_once".into()),
            reason: "no".into(),
        },
        None,
    );
    assert!(matches!(bad_deny, PermissionOutcome::Invalid(_)));
    assert!(!changed);

    let (delivered, changed) = queue.resolve(host, &req_id, PermissionReply::Select("allow_once".into()), Some("user".into()));
    assert!(matches!(delivered, PermissionOutcome::Delivered(_)));
    assert!(changed);
    assert!(queue.is_empty());
    assert!(matches!(
        rx1.await.unwrap(),
        agent_client_protocol_schema::v1::RequestPermissionOutcome::Selected(sel) if sel.option_id.0.as_ref() == "allow_once"
    ));

    // cancel_all drains remaining prompts cleanly.
    let (tx2, rx2) = tokio::sync::oneshot::channel();
    assert!(queue.open(
        host,
        Source::Agy,
        sid,
        IncomingPermission {
            params: RequestPermissionParams {
                session_id: "a1".into(),
                tool_call: None,
                options: vec![PermissionOptionWire {
                    option_id: "allow_once".into(),
                    name: "Allow".into(),
                    kind: PermissionOptionKindWire::AllowOnce,
                }],
            },
            reply: tx2,
        },
        |s| s.to_string(),
    ));
    assert!(queue.cancel_all(host));
    assert!(!queue.cancel_all(host));
    assert!(matches!(
        rx2.await.unwrap(),
        agent_client_protocol_schema::v1::RequestPermissionOutcome::Cancelled
    ));
}

#[tokio::test]
async fn agy_permission_roundtrip_followup_and_archive() {
    let _lock = CHILD_PATH_LOCK.lock().await;
    let home = tempfile::tempdir().expect("tempdir");
    let bin = home.path().join("bin");
    let work = home.path().join("work");
    std::fs::create_dir_all(&bin).expect("bin");
    std::fs::create_dir_all(&work).expect("work");
    let log = home.path().join("agy-log.jsonl");
    install_fake_agy(&bin, &log, None);
    let _path_guard = ChildPathGuard::set(format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default()));

    let (paths, accounts, providers) = setup_agy_providers(home.path());
    let acct = accounts
        .create("Main AGY", AccountProvider::Agy, Credential::NativeLogin)
        .await
        .expect("create account");
    let agy = providers.provider::<Agy>().expect("agy provider");
    let opts = SendOptions {
        account: AccountChoice::Account(acct.id.clone()),
        ..SendOptions::default()
    };
    let work_str = work.to_string_lossy().into_owned();
    let session_id = agy
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: &work_str,
                text: "please ASK_PERM first",
                options: &opts,
            },
        )
        .await
        .expect("start");

    // Wait for the permission prompt to surface on the resident state.
    let mut req_id = None;
    for _ in 0..200 {
        if let Some(state) = agy.run().resident(&session_id) {
            if let Some(id) = state.permission {
                req_id = Some(id);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let req_id = req_id.expect("pending permission surfaced");
    let outcome = agy
        .run()
        .respond_permission(&session_id, &req_id, PermissionReply::Select("allow_once".into()), None)
        .await;
    assert!(matches!(outcome, PermissionOutcome::Delivered(_)), "outcome: {outcome:?}");

    // Wait for first turn to settle.
    for _ in 0..200 {
        if let Some(inj) = providers.injection_for(Source::Agy, &session_id) {
            if inj.state == InjectionRunState::Ok {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        providers.injection_for(Source::Agy, &session_id).map(|i| i.state),
        Some(InjectionRunState::Ok)
    );

    // Send a second follow-up turn to the live resident.
    let _sent = agy
        .run()
        .send(
            providers.gate(),
            SendTo {
                id: &session_id,
                text: "second turn",
                cwd: None,
                options: &SendOptions::default(),
            },
        )
        .await
        .expect("send follow-up");

    for _ in 0..200 {
        let log_raw = std::fs::read_to_string(&log).unwrap_or_default();
        if log_raw.contains("second turn") {
            if let Some(inj) = providers.injection_for(Source::Agy, &session_id) {
                if inj.state == InjectionRunState::Ok {
                    break;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Archive and verify transcript moved cleanly.
    agy.run().archive(providers.gate(), &session_id).await.expect("archive");
    assert!(agy_store(&paths).locate_flat(&session_id).await.is_none());
    assert!(agy_store(&paths).locate_flat_archived(&session_id).await.is_some());
}

#[tokio::test]
async fn agy_auth_login_guards_and_verify_updates_quota_and_clears_auth_limit() {
    let _lock = CHILD_PATH_LOCK.lock().await;
    let home = tempfile::tempdir().expect("tempdir");
    let bin = home.path().join("bin");
    std::fs::create_dir_all(&bin).expect("bin");
    let log = home.path().join("agy-log.jsonl");
    install_fake_agy(&bin, &log, None);
    let _path_guard = ChildPathGuard::set(format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default()));

    let paths = Arc::new(Paths::new(home.path().to_path_buf()));
    let dirs = InstanceDirs::new(&paths.data_dir(), "agy-auth").expect("instance");
    dirs.create().expect("dirs");
    let logins = Logins {
        agy: Arc::new(AgyLogin),
        ..Logins::stand_ins()
    };
    let accounts = Arc::new(AccountsStore::new(paths.clone(), logins.clone()));
    let quota = Arc::new(QuotaCache::new(paths.clone(), logins));
    let terminals = droppen_workbench::terminals::Registry::new(paths.clone(), Arc::new(dirs));
    let rechecked = Arc::new(AtomicBool::new(false));
    let rechecked_cb = rechecked.clone();
    let state = AgyLoginState {
        accounts: accounts.clone(),
        quota: quota.clone(),
        terminals,
        paths: paths.clone(),
        logins: UsageLogins::new(),
        recheck_holds: Arc::new(move || rechecked_cb.store(true, Ordering::SeqCst)),
    };

    // Rejects unknown UUID (404) and non-AGY account (409).
    let missing_id = "11111111-2222-3333-4444-555555555555".to_string();
    assert!(verify_agy_login(State(state.clone()), ApiPath(missing_id.clone())).await.is_err());
    assert!(start_agy_login(State(state.clone()), ApiPath(missing_id)).await.is_err());

    let claude = accounts
        .create("Claude Env", AccountProvider::Claude, Credential::Env(vec![]))
        .await
        .expect("claude account");
    assert!(verify_agy_login(State(state.clone()), ApiPath(claude.id.clone())).await.is_err());
    assert!(start_agy_login(State(state.clone()), ApiPath(claude.id)).await.is_err());

    // Valid AGY account verify populates quota, enables usage, clears Auth limit, and calls recheck_holds.
    let agy_acct = accounts
        .create("AGY Account", AccountProvider::Agy, Credential::NativeLogin)
        .await
        .expect("agy account");
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let _ = accounts.limit_log().record(
        &droppen_accounts::rest::Observation {
            account_id: agy_acct.id.clone(),
            session_id: None,
            source: "agy:test",
            model: None,
            verdict: droppen_accounts::limits::Verdict {
                class: LimitClass::Auth,
                scope: "all".into(),
                until_ms: Some(now_ms + 60_000),
            },
            raw: "expired".into(),
            reason: "expired".into(),
            may_rest: true,
        },
        now_ms,
    );
    assert!(!accounts.limit_log().active_for(&agy_acct.id, now_ms).is_empty());

    let res = verify_agy_login(State(state.clone()), ApiPath(agy_acct.id.clone()))
        .await
        .expect("verify ok")
        .0;
    assert!(res.logged_in, "expected logged_in=true: {res:?}");
    assert!(rechecked.load(Ordering::SeqCst), "recheck_holds invoked on successful verify");
    assert!(
        accounts.limit_log().active_for(&agy_acct.id, now_ms).is_empty(),
        "Auth limit cleared after successful verify"
    );
}
