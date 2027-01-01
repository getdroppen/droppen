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

/// Concurrent send/cold-open and archive/unarchive clash regressions.
mod archive_send_clash;
/// A session reopened for a message, opened outside the spawn gate.
mod cold_open;
/// Crash-recovery of pending messages across restarts.
mod restart_pending;

/// Write a fake `agy` executable into `bin_dir` that handles both:
/// - `agy usage --json` (returning per-HOME quota JSON)
/// - `agy acp ...` (minimal JSON-RPC 2.0 ACP server supporting `initialize`,
///   `session/new`, `session/prompt`, and simulating a rate limit on a
///   configured `--gemini-dir` marker); in the working directory, a
///   `fail_load_internal` file answers `session/load` with an internal error,
///   and a `replay_on_load` file has it replay three updates before it answers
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
            mcp_names = [s.get("name", "") for s in msg.get("params", {{}}).get("mcpServers", [])]
            log({{"cmd": "open", "method": "session/new", "sid": sid, "pid": os.getpid(), "mcpServers": mcp_names, "gemini_dir": gemini_dir}})
            while os.path.exists(os.path.join(os.getcwd(), "hold_new")):
                import time
                time.sleep(0.02)
            if os.path.exists(os.path.join(os.getcwd(), "fail_spawn")):
                sys.stderr.write("simulated spawn open failure\n")
                sys.stderr.flush()
                sys.exit(4)
            if os.path.exists(os.path.join(os.getcwd(), "slow_open")):
                import time
                time.sleep(0.4)
            if "bad-mcp" in mcp_names:
                err = {{"jsonrpc": "2.0", "id": req_id, "error": {{"code": -32000, "message": "failed to start MCP server bad-mcp"}}}}
                sys.stdout.write(json.dumps(err) + "\n")
                sys.stdout.flush()
                continue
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
            elif "FAIL_SENT_TURN" in prompt_text:
                err = {{
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": {{
                        "code": -32000,
                        "message": "simulated turn failure after prompt"
                    }}
                }}
                sys.stdout.write(json.dumps(err) + "\n")
                sys.stdout.flush()
            else:
                if "HOLD_TURN" in prompt_text:
                    import time
                    deadline = time.monotonic() + 15.0
                    while time.monotonic() < deadline and not os.path.exists(os.path.join(os.getcwd(), "release_turn")):
                        if os.path.exists(os.path.join(os.getcwd(), "exit_turn")):
                            sys.exit(1)
                        time.sleep(0.02)
                if "SPAWN_BRIDGE" in prompt_text and os.path.exists(os.path.join(os.getcwd(), "spawn_bridge")):
                    import subprocess, time
                    bridge = os.path.join(os.getcwd(), "spawn_bridge")
                    with open(bridge, "r", encoding="utf-8") as bf:
                        cmd_parts = json.loads(bf.read())
                    subprocess.Popen(cmd_parts, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                    time.sleep(0.05)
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
                exit_once = os.path.join(os.getcwd(), "exit_after_load_once")
                if os.path.exists(exit_once):
                    os.remove(exit_once)
                    os._exit(1)
        elif method == "session/load":
            params = msg.get("params", {{}})
            sid = params.get("sessionId", "")
            mcp_names = [s.get("name", "") for s in params.get("mcpServers", [])]
            log({{"cmd": "open", "method": "session/load", "sid": sid, "pid": os.getpid(), "mcpServers": mcp_names, "gemini_dir": gemini_dir}})
            while os.path.exists(os.path.join(os.getcwd(), "hold_load")):
                import time
                time.sleep(0.02)
            if os.path.exists(os.path.join(os.getcwd(), "fail_spawn")):
                sys.stderr.write("simulated load open failure\n")
                sys.stderr.flush()
                sys.exit(4)
            if os.path.exists(os.path.join(os.getcwd(), "slow_open")):
                import time
                time.sleep(0.4)
            if os.path.exists(os.path.join(os.getcwd(), "fail_load")):
                err = {{"jsonrpc": "2.0", "id": req_id, "error": {{"code": -32000, "message": "session not found on this account"}}}}
                sys.stdout.write(json.dumps(err) + "\n")
                sys.stdout.flush()
                continue
            if os.path.exists(os.path.join(os.getcwd(), "fail_load_internal")):
                err = {{"jsonrpc": "2.0", "id": req_id, "error": {{"code": -32603, "message": "internal error"}}}}
                sys.stdout.write(json.dumps(err) + "\n")
                sys.stdout.flush()
                continue
            if os.path.exists(os.path.join(os.getcwd(), "replay_on_load")):
                for i in range(3):
                    update = {{"sessionUpdate": "agent_message_chunk", "content": {{"type": "text", "text": f"replayed {{i}}"}}}}
                    sys.stdout.write(json.dumps({{"jsonrpc": "2.0", "method": "session/update", "params": {{"sessionId": sid, "update": update}}}}) + "\n")
            if "bad-mcp" in mcp_names:
                err = {{"jsonrpc": "2.0", "id": req_id, "error": {{"code": -32000, "message": "failed to start MCP server bad-mcp"}}}}
                sys.stdout.write(json.dumps(err) + "\n")
                sys.stdout.flush()
                continue
            else:
                resp = {{
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {{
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
                exit_once = os.path.join(os.getcwd(), "exit_after_load_once")
                if os.path.exists(exit_once):
                    os.remove(exit_once)
                    os._exit(1)
        elif method == "session/set_config_option":
            params = msg.get("params", {{}})
            log({{"cmd": "set_config_option", "sid": params.get("sessionId", ""), "configId": params.get("configId", ""), "value": params.get("value", "")}})
            while os.path.exists(os.path.join(os.getcwd(), "hold_config")):
                import time
                time.sleep(0.02)
            sys.stdout.write(json.dumps({{"jsonrpc": "2.0", "id": req_id, "result": {{"configOptions": []}}}}) + "\n")
            sys.stdout.flush()
        elif method == "session/set_mode":
            params = msg.get("params", {{}})
            log({{"cmd": "set_mode", "sid": params.get("sessionId", ""), "mode": params.get("modeId", ""), "pid": os.getpid()}})
            sys.stdout.write(json.dumps({{"jsonrpc": "2.0", "id": req_id, "result": {{}}}}) + "\n")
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
    let now_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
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

struct MockLease {
    expired: Arc<AtomicBool>,
    dropped: Arc<AtomicBool>,
}

impl droppen_provider::McpLease for MockLease {
    fn expired(&self) -> bool {
        self.expired.load(Ordering::Acquire)
    }
}

impl Drop for MockLease {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::Release);
    }
}

struct MockMcpDecoration {
    host_servers: std::sync::Mutex<Vec<droppen_provider::StdioMcpServer>>,
    extra_servers: std::sync::Mutex<Vec<droppen_provider::StdioMcpServer>>,
    leases: std::sync::Mutex<Vec<(Arc<AtomicBool>, Arc<AtomicBool>)>>,
}

impl MockMcpDecoration {
    fn new(host_servers: Vec<droppen_provider::StdioMcpServer>, extra_servers: Vec<droppen_provider::StdioMcpServer>) -> Arc<Self> {
        Arc::new(Self {
            host_servers: std::sync::Mutex::new(host_servers),
            extra_servers: std::sync::Mutex::new(extra_servers),
            leases: std::sync::Mutex::new(Vec::new()),
        })
    }

    fn set_extra(&self, servers: Vec<droppen_provider::StdioMcpServer>) {
        *self.extra_servers.lock().unwrap_or_else(|e| e.into_inner()) = servers;
    }

    fn lease_states(&self) -> Vec<(bool, bool)> {
        self.leases
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(exp, drop_flag)| (exp.load(Ordering::Acquire), drop_flag.load(Ordering::Acquire)))
            .collect()
    }

    fn expire_latest_lease(&self) {
        if let Some((exp, _)) = self.leases.lock().unwrap_or_else(|e| e.into_inner()).last() {
            exp.store(true, Ordering::Release);
        }
    }
}

impl droppen_provider::SpawnDecoration for MockMcpDecoration {
    fn decorate<'a>(
        &'a self,
        _source: Source,
        _id: &'a str,
        _env: &'a mut droppen_base::process_env::Env,
    ) -> futures_util::future::BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    fn mcp_servers<'a>(&'a self, source: Source, _id: &'a str) -> futures_util::future::BoxFuture<'a, Vec<droppen_provider::StdioMcpServer>> {
        assert_eq!(source, Source::Agy);
        let list = self.host_servers.lock().unwrap_or_else(|e| e.into_inner()).clone();
        Box::pin(async move { list })
    }

    fn extra_mcp_servers<'a>(
        &'a self,
        source: Source,
        _id: &'a str,
        agent: &'a str,
    ) -> futures_util::future::BoxFuture<'a, droppen_provider::ExtraMcp> {
        assert_eq!(source, Source::Agy);
        assert_eq!(agent, "agy");
        let servers = self.extra_servers.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let lease: Option<Arc<dyn droppen_provider::McpLease>> = if servers.is_empty() {
            None
        } else {
            let expired = Arc::new(AtomicBool::new(false));
            let dropped = Arc::new(AtomicBool::new(false));
            self.leases
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((expired.clone(), dropped.clone()));
            Some(Arc::new(MockLease { expired, dropped }))
        };
        Box::pin(async move { droppen_provider::ExtraMcp { servers, lease } })
    }

    fn extra_mcp_specs<'a>(&'a self, agent: &'a str) -> futures_util::future::BoxFuture<'a, Vec<droppen_provider::StdioMcpServer>> {
        assert_eq!(agent, "agy");
        let servers = self.extra_servers.lock().unwrap_or_else(|e| e.into_inner()).clone();
        Box::pin(async move { servers })
    }
}

fn setup_agy_with_decoration(
    home: &Path,
    decoration: Arc<dyn droppen_provider::SpawnDecoration>,
) -> (Arc<Paths>, Arc<AccountsStore>, Arc<ProviderRegistry>) {
    let paths = Arc::new(Paths::new(home.to_path_buf()));
    let dirs = InstanceDirs::new(&paths.data_dir(), "agy-mcp-test").expect("valid instance");
    dirs.create().expect("dirs");
    let logins = Logins {
        agy: Arc::new(AgyLogin),
        ..Logins::stand_ins()
    };
    let accounts = Arc::new(AccountsStore::new(paths.clone(), logins.clone()));
    let quota = Arc::new(QuotaCache::new(paths.clone(), logins));
    let injections = InjectionRegistry::new(paths.clone(), &dirs, accounts.clone(), quota, decoration);
    let providers = ProviderRegistry::new(injections, |reg, inj| {
        reg.register(Arc::new(Agy::new(inj.clone())));
    });
    (paths, accounts, providers)
}

fn read_open_events(log: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|entry| entry["cmd"] == "open")
        .collect()
}

async fn wait_turn_done(providers: &ProviderRegistry, session_id: &str, min_prompts: usize, log: &Path) {
    for _ in 0..300 {
        let prompts = std::fs::read_to_string(log)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .filter(|v| v["cmd"] == "prompt")
            .count();
        if prompts >= min_prompts {
            if let Some(inj) = providers.injection_for(Source::Agy, session_id) {
                if inj.state != InjectionRunState::Running {
                    return;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for {min_prompts} turn(s) to finish");
}

#[tokio::test]
async fn agy_injects_mcp_on_start_rotation_and_cold_recovery_fallback() {
    let home = tempfile::tempdir().expect("tempdir");
    let bin = home.path().join("bin");
    let work = home.path().join("work");
    std::fs::create_dir_all(&bin).expect("bin");
    std::fs::create_dir_all(&work).expect("work");
    let log = home.path().join("agy-log.jsonl");

    let host_mcp = droppen_provider::StdioMcpServer {
        name: "droppen-agents".into(),
        command: PathBuf::from("/usr/bin/env"),
        args: vec!["true".into()],
        env: Vec::new(),
    };
    let extra_mcp = droppen_provider::StdioMcpServer {
        name: "memory-a".into(),
        command: PathBuf::from("/usr/bin/env"),
        args: vec!["true".into()],
        env: Vec::new(),
    };
    let refused_mcp = droppen_provider::StdioMcpServer {
        name: "bad-mcp".into(),
        command: PathBuf::from("/usr/bin/env"),
        args: vec!["true".into()],
        env: Vec::new(),
    };
    let decoration = MockMcpDecoration::new(vec![host_mcp], vec![extra_mcp, refused_mcp]);
    let (paths, accounts, providers) = setup_agy_with_decoration(home.path(), decoration.clone());
    let acct_a = accounts
        .create("Account A", AccountProvider::Agy, Credential::NativeLogin)
        .await
        .expect("acct A");
    let acct_b = accounts
        .create("Account B", AccountProvider::Agy, Credential::NativeLogin)
        .await
        .expect("acct B");

    let agy_bin = install_fake_agy(&bin, &log, Some(&acct_a.id));
    let _bin_guard = crate::testing::AgyBinGuard::for_home(home.path(), &agy_bin);

    let agy = providers.provider::<Agy>().expect("agy provider");
    let opts = SendOptions {
        account: AccountChoice::Account(acct_a.id.clone()),
        ..SendOptions::default()
    };
    let work_str = work.to_string_lossy().into_owned();
    let session_id = agy
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: &work_str,
                text: "first turn",
                options: &opts,
            },
        )
        .await
        .expect("start");
    wait_turn_done(&providers, &session_id, 2, &log).await;

    // Both initial start (A) and rotation respawn (B) attempted host + extra MCP
    // and fell back cleanly after the agent refused `bad-mcp`.
    let opens = read_open_events(&log);
    let accepted: Vec<&serde_json::Value> = opens
        .iter()
        .filter(|o| o["mcpServers"] == serde_json::json!(["droppen-agents", "memory-a"]))
        .collect();
    assert_eq!(accepted.len(), 2, "start + rotation respawn after dropping bad-mcp: {opens:?}");
    // Lease #0 was dropped on rotation respawn; lease #1 is still held.
    let leases = decoration.lease_states();
    assert_eq!(leases.len(), 2);
    assert!(leases[0].1, "first lease dropped on respawn");
    assert!(!leases[1].1, "second lease still active");

    // AgentRefused notice for `bad-mcp` was written once (not duplicated on respawn).
    let transcript_path = agy_store(&paths).locate_flat(&session_id).await.expect("transcript");
    let raw = std::fs::read_to_string(&transcript_path).expect("read transcript");
    let notice_count = raw
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|v| v["type"] == "mcp_notice")
        .count();
    assert_eq!(notice_count, 1, "deduplicated notice across respawn: {raw}");
    assert!(agy.agy_runs().has_mcp_notices(&session_id));

    // Shut down live driver, then fail `session/load` on cold recovery: must
    // restart a fresh process and call `session/new` with a fresh lease.
    agy.agy_runs().handle_for_test(&session_id).expect("handle").shutdown().await;
    assert!(decoration.lease_states()[1].1, "second lease dropped on shutdown");

    std::fs::write(work.join("fail_load"), "1").expect("fail_load");
    agy.run()
        .send(
            providers.gate(),
            SendTo {
                id: &session_id,
                text: "cold fallback",
                cwd: None,
                options: &SendOptions::default(),
            },
        )
        .await
        .expect("cold fallback send");
    wait_turn_done(&providers, &session_id, 3, &log).await;

    let opens = read_open_events(&log);
    let failed_load = opens
        .iter()
        .find(|o| o["method"] == "session/load")
        .expect("attempted session/load before fallback");
    let fresh_open = opens.last().expect("fresh session/new after fallback");
    assert_eq!(fresh_open["method"], "session/new");
    assert_ne!(failed_load["pid"], fresh_open["pid"], "cold fallback must restart a fresh process");
    assert_eq!(fresh_open["mcpServers"], serde_json::json!(["droppen-agents", "memory-a"]));
    let leases = decoration.lease_states();
    assert_eq!(leases.len(), 4);
    assert!(leases[2].1, "failed load lease dropped");
    assert!(!leases[3].1, "fresh fallback lease active");

    // Archive clears `mcp_noticed` and drops the live lease.
    agy.run().archive(providers.gate(), &session_id).await.expect("archive");
    assert!(!agy.agy_runs().has_mcp_notices(&session_id), "archive clears mcp_noticed");
    assert!(decoration.lease_states()[3].1, "archive drops live lease");
    let _ = acct_b;
}

#[tokio::test]
async fn agy_renew_extra_mcp_filters_agents_and_expired_lease_respawns() {
    let home = tempfile::tempdir().expect("tempdir");
    let bin = home.path().join("bin");
    let work = home.path().join("work");
    std::fs::create_dir_all(&bin).expect("bin");
    std::fs::create_dir_all(&work).expect("work");
    let log = home.path().join("agy-log.jsonl");

    let extra_a = droppen_provider::StdioMcpServer {
        name: "memory-a".into(),
        command: PathBuf::from("/usr/bin/env"),
        args: vec!["true".into()],
        env: Vec::new(),
    };
    let extra_b = droppen_provider::StdioMcpServer {
        name: "memory-b".into(),
        command: PathBuf::from("/usr/bin/env"),
        args: vec!["true".into()],
        env: Vec::new(),
    };
    let decoration = MockMcpDecoration::new(Vec::new(), vec![extra_a]);
    let (_paths, _accounts, providers) = setup_agy_with_decoration(home.path(), decoration.clone());
    let agy_bin = install_fake_agy(&bin, &log, None);
    let _bin_guard = crate::testing::AgyBinGuard::for_home(home.path(), &agy_bin);

    let agy = providers.provider::<Agy>().expect("agy provider");
    let work_str = work.to_string_lossy().into_owned();
    let session_id = agy
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: &work_str,
                text: "hello",
                options: &SendOptions::default(),
            },
        )
        .await
        .expect("start");
    wait_turn_done(&providers, &session_id, 1, &log).await;

    // Unrelated agent filter leaves the live AGY session untouched.
    providers.renew_extra_mcp(&["opencode".to_string()]).await;
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(agy.run().resident(&session_id).is_some(), "unrelated agent filter must not retire agy");

    // Matching "agy" filter retires the idle session immediately.
    decoration.set_extra(vec![extra_b]);
    providers.renew_extra_mcp(&["agy".to_string()]).await;
    for _ in 0..100 {
        if agy.run().resident(&session_id).is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(agy.run().resident(&session_id).is_none(), "idle agy session retired on renew_extra_mcp");
    assert!(decoration.lease_states()[0].1, "first lease dropped on idle refresh retirement");

    // Next send cold-reopens with the updated server list via session/load.
    agy.run()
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
        .expect("send after retire");
    wait_turn_done(&providers, &session_id, 2, &log).await;
    let opens = read_open_events(&log);
    assert_eq!(opens.len(), 2);
    assert_eq!(opens[1]["method"], "session/load");
    assert_eq!(opens[1]["mcpServers"], serde_json::json!(["memory-b"]));

    // Expiring the lease causes the next turn to respawn before prompting.
    decoration.expire_latest_lease();
    agy.run()
        .send(
            providers.gate(),
            SendTo {
                id: &session_id,
                text: "after lease expiry",
                cwd: None,
                options: &SendOptions::default(),
            },
        )
        .await
        .expect("send after lease expiry");
    wait_turn_done(&providers, &session_id, 3, &log).await;
    let opens = read_open_events(&log);
    assert_eq!(opens.len(), 3, "expired lease triggered respawn: {opens:?}");
    assert_eq!(opens[2]["method"], "session/load");

    agy.run().archive(providers.gate(), &session_id).await.expect("archive");
}

#[tokio::test]
async fn agy_idle_retire_exempts_extra_mcp_bridge_child() {
    let home = tempfile::tempdir().expect("tempdir");
    let bin = home.path().join("bin");
    let work = home.path().join("work");
    std::fs::create_dir_all(&bin).expect("bin");
    std::fs::create_dir_all(&work).expect("work");
    let log = home.path().join("agy-log.jsonl");

    // A Python child process whose command and args carry no "mcp" substring so
    // it is ONLY exempted if `driver/idle.rs` passes `extra_mcp_specs("agy")`.
    let bridge_script = bin.join("custom-bridge-helper");
    std::fs::write(&bridge_script, "#!/usr/bin/env python3\nimport time\ntime.sleep(30)\n").expect("write bridge");
    std::fs::set_permissions(&bridge_script, std::fs::Permissions::from_mode(0o755)).expect("chmod bridge");
    let bridge_spec = droppen_provider::StdioMcpServer {
        name: "memory".into(),
        command: bridge_script.clone(),
        args: vec!["serve-proxy".into()],
        env: Vec::new(),
    };
    std::fs::write(
        work.join("spawn_bridge"),
        serde_json::to_string(&vec![bridge_script.to_string_lossy().to_string(), "serve-proxy".to_string()]).expect("json"),
    )
    .expect("write spawn_bridge");

    let decoration = MockMcpDecoration::new(Vec::new(), vec![bridge_spec]);
    let (_paths, _accounts, providers) = setup_agy_with_decoration(home.path(), decoration);
    let agy_bin = install_fake_agy(&bin, &log, None);
    let _bin_guard = crate::testing::AgyBinGuard::for_home(home.path(), &agy_bin);

    let agy = providers.provider::<Agy>().expect("agy provider");
    agy.agy_runs().set_idle_override(Some(Some(Duration::from_millis(150))));

    let work_str = work.to_string_lossy().into_owned();
    let session_id = agy
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: &work_str,
                text: "SPAWN_BRIDGE then idle",
                options: &SendOptions::default(),
            },
        )
        .await
        .expect("start");
    wait_turn_done(&providers, &session_id, 1, &log).await;

    // Despite the running bridge child spawned during the turn, idle
    // retirement must exempt it via `extra_mcp_specs("agy")` and retire promptly.
    for _ in 0..40 {
        if agy.run().resident(&session_id).is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        agy.run().resident(&session_id).is_none(),
        "idle retirement must exempt extra MCP bridge descendants"
    );
}

#[tokio::test]
async fn agy_archive_and_respawn_do_not_deadlock_and_failed_respawn_exits_driver() {
    let home = tempfile::tempdir().expect("tempdir");
    let bin = home.path().join("bin");
    let work = home.path().join("work");
    std::fs::create_dir_all(&bin).expect("bin");
    std::fs::create_dir_all(&work).expect("work");
    let log = home.path().join("agy-log.jsonl");

    let decoration = MockMcpDecoration::new(Vec::new(), Vec::new());
    let (_paths, _accounts, providers) = setup_agy_with_decoration(home.path(), decoration);
    let agy_bin = install_fake_agy(&bin, &log, None);
    let _bin_guard = crate::testing::AgyBinGuard::for_home(home.path(), &agy_bin);

    let agy = providers.provider::<Agy>().expect("agy provider");
    let work_str = work.to_string_lossy().into_owned();
    let session_id = agy
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: &work_str,
                text: "initial turn",
                options: &SendOptions::default(),
            },
        )
        .await
        .expect("start");
    wait_turn_done(&providers, &session_id, 1, &log).await;

    // Trigger a slow Turbo respawn concurrently with `archive`: must complete
    // promptly without SpawnGate AB-BA deadlock.
    std::fs::write(work.join("slow_open"), "1").expect("slow_open");
    agy.run().permission_picked(&session_id, droppen_provider::models::TURBO_PERMISSION);
    let archive_result = tokio::time::timeout(Duration::from_secs(10), agy.run().archive(providers.gate(), &session_id))
        .await
        .expect("archive must never deadlock against respawn");

    // If archive ran after respawn or refused while busy, ensure session is
    // still healthy; if archive succeeded, unarchive before the zombie test.
    if archive_result.is_ok() {
        agy.run().unarchive(providers.gate(), &session_id).await.expect("unarchive");
        agy.run()
            .send(
                providers.gate(),
                SendTo {
                    id: &session_id,
                    text: "revive",
                    cwd: None,
                    options: &SendOptions::default(),
                },
            )
            .await
            .expect("revive");
        wait_turn_done(&providers, &session_id, 2, &log).await;
    } else {
        // Wait for the slow respawn to finish settling.
        for _ in 0..100 {
            if agy.run().resident(&session_id).is_some_and(|s| s.phase == droppen_provider::Phase::Idle) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    }
    let _ = std::fs::remove_file(work.join("slow_open"));

    // Now force the next respawn (Turbo toggle via PermissionPicked) to fail:
    // the driver must exit cleanly instead of remaining a zombie.
    std::fs::write(work.join("fail_spawn"), "1").expect("fail_spawn");
    let currently_turbo = agy.run().resident(&session_id).and_then(|s| s.turbo.map(|t| t.on)).unwrap_or(false);
    let next_perm = if currently_turbo {
        "auto"
    } else {
        droppen_provider::models::TURBO_PERMISSION
    };
    agy.run().permission_picked(&session_id, next_perm);

    for _ in 0..150 {
        if agy.run().resident(&session_id).is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        agy.run().resident(&session_id).is_none(),
        "failed respawn after killing old process must exit driver cleanly (no zombie)"
    );
}

#[tokio::test]
async fn agy_failed_respawn_with_queued_messages_reports_all_and_exits_driver() {
    let home = tempfile::tempdir().expect("tempdir");
    let bin = home.path().join("bin");
    let work = home.path().join("work");
    std::fs::create_dir_all(&bin).expect("bin");
    std::fs::create_dir_all(&work).expect("work");
    let log = home.path().join("agy-log.jsonl");

    let decoration = MockMcpDecoration::new(Vec::new(), Vec::new());
    let (paths, _accounts, providers) = setup_agy_with_decoration(home.path(), decoration);
    let agy_bin = install_fake_agy(&bin, &log, None);
    let _bin_guard = crate::testing::AgyBinGuard::for_home(home.path(), &agy_bin);

    let agy = providers.provider::<Agy>().expect("agy provider");
    let work_str = work.to_string_lossy().into_owned();
    let session_id = agy
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: &work_str,
                text: "HOLD_TURN initial",
                options: &SendOptions::default(),
            },
        )
        .await
        .expect("start");

    // Wait for the initial held turn to be actively running.
    for _ in 0..200 {
        if agy
            .run()
            .resident(&session_id)
            .is_some_and(|s| s.phase == droppen_provider::Phase::Working)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Queue two follow-up messages behind the held turn.
    let s1 = agy
        .run()
        .send(
            providers.gate(),
            SendTo {
                id: &session_id,
                text: "queued one",
                cwd: None,
                options: &SendOptions::default(),
            },
        )
        .await
        .expect("queue 1");
    let s2 = agy
        .run()
        .send(
            providers.gate(),
            SendTo {
                id: &session_id,
                text: "queued two",
                cwd: None,
                options: &SendOptions::default(),
            },
        )
        .await
        .expect("queue 2");
    assert!(s1.queued && s1.position == Some(1), "s1={s1:?}");
    assert!(s2.queued && s2.position == Some(2), "s2={s2:?}");

    // Force the respawn between turn 1 and `queued one` to fail after kill.
    std::fs::write(work.join("fail_spawn"), "1").expect("fail_spawn");
    providers.renew_extra_mcp(&["agy".to_string()]).await;
    std::fs::write(work.join("release_turn"), "1").expect("release_turn");

    // Driver MUST exit cleanly (not linger as a zombie because `queued two`
    // remained in `state.queue`).
    for _ in 0..200 {
        if agy.run().resident(&session_id).is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        agy.run().resident(&session_id).is_none(),
        "driver must exit cleanly after post-kill respawn failure even with remaining queued messages"
    );

    // Transcript MUST contain both the respawn error for `queued one` and a
    // visible error reporting that `queued two` was not sent.
    let transcript_path = agy_store(&paths).locate_flat(&session_id).await.expect("transcript");
    let raw = std::fs::read_to_string(&transcript_path).expect("read transcript");
    let errors: Vec<String> = raw
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|v| v["type"] == "error")
        .filter_map(|v| v["message"].as_str().map(str::to_owned))
        .collect();
    assert!(
        errors.len() >= 2,
        "expected errors for both failed respawn and remaining queued message: {errors:#?}"
    );
    assert!(
        errors.iter().any(|e| e.contains("1 queued message(s) were not sent")),
        "missing queued-message drop notice: {errors:#?}"
    );

    // Once the binary recovers, a fresh send cold-starts cleanly.
    std::fs::remove_file(work.join("fail_spawn")).expect("rm fail_spawn");
    agy.run()
        .send(
            providers.gate(),
            SendTo {
                id: &session_id,
                text: "after recovery",
                cwd: None,
                options: &SendOptions::default(),
            },
        )
        .await
        .expect("send after recovery");
    wait_turn_done(&providers, &session_id, 2, &log).await;
    agy.run().archive(providers.gate(), &session_id).await.expect("archive");
}

#[tokio::test]
async fn agy_failed_resolve_during_respawn_preserves_mcp_refresh() {
    let home = tempfile::tempdir().expect("tempdir");
    let bin = home.path().join("bin");
    let work = home.path().join("work");
    std::fs::create_dir_all(&bin).expect("bin");
    std::fs::create_dir_all(&work).expect("work");
    let log = home.path().join("agy-log.jsonl");

    let extra_a = droppen_provider::StdioMcpServer {
        name: "memory-a".into(),
        command: PathBuf::from("/usr/bin/env"),
        args: vec!["true".into()],
        env: Vec::new(),
    };
    let decoration = MockMcpDecoration::new(Vec::new(), vec![extra_a]);
    let (paths, accounts, providers) = setup_agy_with_decoration(home.path(), decoration);
    let acct = accounts
        .create("Ephemeral AGY", AccountProvider::Agy, Credential::NativeLogin)
        .await
        .expect("create account");

    let agy_bin = install_fake_agy(&bin, &log, None);
    let _bin_guard = crate::testing::AgyBinGuard::for_home(home.path(), &agy_bin);

    let agy = providers.provider::<Agy>().expect("agy provider");
    let work_str = work.to_string_lossy().into_owned();
    let opts = SendOptions {
        account: AccountChoice::Account(acct.id.clone()),
        ..SendOptions::default()
    };
    let session_id = agy
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: &work_str,
                text: "HOLD_TURN on account",
                options: &opts,
            },
        )
        .await
        .expect("start");

    for _ in 0..200 {
        if agy
            .run()
            .resident(&session_id)
            .is_some_and(|s| s.phase == droppen_provider::Phase::Working)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Delete the bound account so `AgyLaunchSpec::resolve` inside `respawn`
    // fails, while `mcp_refresh` is armed and a follow-up message is queued.
    accounts.delete(&acct.id).await.expect("delete account");
    providers.renew_extra_mcp(&["agy".to_string()]).await;
    agy.run()
        .send(
            providers.gate(),
            SendTo {
                id: &session_id,
                text: "fails resolve",
                cwd: None,
                options: &SendOptions::default(),
            },
        )
        .await
        .expect("queue follow-up");
    std::fs::write(work.join("release_turn"), "1").expect("release_turn");

    // Because `mcp_refresh` is NOT cleared before `resolve` fails, once the
    // queued turn fails and the driver returns idle, `try_renew_mcp` must
    // immediately retire the stale process instead of staying alive with a
    // dropped refresh flag.
    for _ in 0..200 {
        if agy.run().resident(&session_id).is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        agy.run().resident(&session_id).is_none(),
        "pending mcp_refresh must survive a failed AgyLaunchSpec::resolve and retire the idle process"
    );
    let transcript_path = agy_store(&paths).locate_flat(&session_id).await.expect("transcript");
    let raw = std::fs::read_to_string(&transcript_path).expect("read transcript");
    assert!(raw.contains("\"type\":\"error\""), "resolve failure recorded in transcript: {raw}");
}

#[tokio::test]
async fn agy_non_turbo_permission_mode_restores_across_mcp_respawn() {
    let home = tempfile::tempdir().expect("tempdir");
    let bin = home.path().join("bin");
    let work = home.path().join("work");
    std::fs::create_dir_all(&bin).expect("bin");
    std::fs::create_dir_all(&work).expect("work");
    let log = home.path().join("agy-log.jsonl");

    let decoration = MockMcpDecoration::new(Vec::new(), Vec::new());
    let (_paths, _accounts, providers) = setup_agy_with_decoration(home.path(), decoration);
    let agy_bin = install_fake_agy(&bin, &log, None);
    let _bin_guard = crate::testing::AgyBinGuard::for_home(home.path(), &agy_bin);

    let agy = providers.provider::<Agy>().expect("agy provider");
    let work_str = work.to_string_lossy().into_owned();
    let plan_opts = SendOptions {
        permission: Some("plan".to_string()),
        ..SendOptions::default()
    };
    let session_id = agy
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: &work_str,
                text: "HOLD_TURN in plan mode",
                options: &plan_opts,
            },
        )
        .await
        .expect("start");

    for _ in 0..200 {
        if agy
            .run()
            .resident(&session_id)
            .is_some_and(|s| s.phase == droppen_provider::Phase::Working)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Trigger MCP refresh mid-turn and queue a follow-up with NO explicit
    // permission: respawn reloads with default mode "auto", so `respawn` must
    // restore the prior non-Turbo mode "plan".
    providers.renew_extra_mcp(&["agy".to_string()]).await;
    agy.run()
        .send(
            providers.gate(),
            SendTo {
                id: &session_id,
                text: "after mcp respawn",
                cwd: None,
                options: &SendOptions::default(),
            },
        )
        .await
        .expect("queue follow-up");
    std::fs::write(work.join("release_turn"), "1").expect("release_turn");
    wait_turn_done(&providers, &session_id, 2, &log).await;

    let set_modes: Vec<serde_json::Value> = std::fs::read_to_string(&log)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|v| v["cmd"] == "set_mode")
        .collect();
    assert_eq!(set_modes.len(), 2, "initial turn + restored after MCP respawn: {set_modes:?}");
    assert_eq!(set_modes[0]["mode"], "plan");
    assert_eq!(set_modes[1]["mode"], "plan");
    assert_ne!(set_modes[0]["pid"], set_modes[1]["pid"]);
    assert_eq!(
        agy.run().resident(&session_id).and_then(|s| s.turbo.and_then(|t| t.mode.0)),
        Some("plan".to_string())
    );
    agy.run().archive(providers.gate(), &session_id).await.expect("archive");
}

/// Cold-resuming a legacy unbound Antigravity session lazily adopts and binds
/// the Antigravity `Local` account when one exists so rests and quota readings
/// follow its UUID.
#[tokio::test]
async fn legacy_unbound_agy_session_lazily_binds_to_agy_local_on_resume() {
    use droppen_accounts::login::Logins;
    use droppen_accounts::quota::QuotaCache;
    use droppen_accounts::store::{AccountProvider, AccountsStore, Credential};
    use droppen_base::process_env::Env;
    use droppen_instance::instance::InstanceDirs;

    struct NoopDecoration;
    impl droppen_provider::SpawnDecoration for NoopDecoration {
        fn decorate<'a>(&'a self, _source: Source, _id: &'a str, _env: &'a mut Env) -> futures_util::future::BoxFuture<'a, ()> {
            Box::pin(async {})
        }
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let paths = Arc::new(Paths::new(dir.path().to_path_buf()));
    let instance = InstanceDirs::new(&paths.data_dir(), "default").expect("instance dirs");
    let accounts = Arc::new(AccountsStore::new(paths.clone(), Logins::stand_ins()));
    let quota = Arc::new(QuotaCache::new(paths.clone(), Logins::stand_ins()));
    let reg = droppen_provider::InjectionRegistry::new(paths, &instance, accounts.clone(), quota, Arc::new(NoopDecoration));
    let runs = crate::AgyRuns::new(reg.host.clone(), Arc::new(NoopDecoration));

    let legacy_sid = "55555555-6666-4777-8888-999999999999";
    assert_eq!(runs.resolve_resume_account(legacy_sid).await.expect("no local yet"), None);

    let local = accounts
        .create("Local AGY", AccountProvider::Agy, Credential::Local)
        .await
        .expect("create agy local");
    let resolved = runs.resolve_resume_account(legacy_sid).await.expect("lazy bind");
    assert_eq!(resolved.as_deref(), Some(local.id.as_str()));
    assert_eq!(
        accounts.session_account_id_for(legacy_sid, AccountProvider::Agy).await.as_deref(),
        Some(local.id.as_str()),
        "legacy unbound AGY session must be lazily bound to AGY Local"
    );
}

/// Reopening an idle session's conversation, or not.
mod reopen_refusal;
