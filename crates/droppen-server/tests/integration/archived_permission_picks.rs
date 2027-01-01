//! End-to-end HTTP regressions for dangerous permission picks across archive,
//! archive/pick clash, and unarchive cycles for both ACP and Antigravity.

use crate::support;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use droppen_drive::composer_prefs::{ComposerChoice, ComposerPrefsStore};
use droppen_http::openapi_ext::Optional;
use droppen_instance::instance::DEFAULT_INSTANCE;
use droppen_instance::paths::Paths;
use droppen_provider::models::ModelRule;
use droppen_sessions::Source;
use serde_json::{json, Value};
use support::common::{self, http_json, RunsCleanupGuard as CleanupGuard};
use support::Probe;

const LEADER_ID: &str = "dddddddd-1111-4111-8111-dddddddddddd";
const FAKE_AGENT: &str = include_str!("../support/fake_acp_agent.py");

const FAKE_CLAUDE: &str = r#"#!/usr/bin/env python3
import json, os, sys

cwd = os.getcwd()
def p(name): return os.path.join(cwd, name)

with open(p("argv.txt"), "a", encoding="utf-8") as fp:
    fp.write(" ".join(sys.argv[1:]) + "\n")

session = ""
prev = ""
for arg in sys.argv[1:]:
    if prev in ("--resume", "--session-id"):
        session = arg
    prev = arg

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

emit({"type": "system", "subtype": "init", "session_id": session, "model": "claude-sonnet-4-6"})

home = os.path.dirname(cwd)
cfg_dir = os.environ.get("CLAUDE_CONFIG_DIR") or os.path.join(home, ".claude")
if cfg_dir and session:
    proj_dir = os.path.join(cfg_dir, "projects", "-ws")
    os.makedirs(proj_dir, exist_ok=True)
    tpath = os.path.join(proj_dir, f"{session}.jsonl")
    if not os.path.exists(tpath):
        with open(tpath, "w", encoding="utf-8") as fp:
            fp.write(json.dumps({
                "type": "user",
                "cwd": cwd,
                "timestamp": "2026-01-01T00:00:00.000Z",
                "message": {"role": "user", "content": [{"type": "text", "text": "hello"}]}
            }, separators=(",", ":")) + "\n")
            fp.write(json.dumps({
                "type": "assistant",
                "cwd": cwd,
                "timestamp": "2026-01-01T00:00:01.000Z",
                "message": {"role": "assistant", "model": "claude-sonnet-4-6", "content": [{"type": "text", "text": "ok"}]}
            }, separators=(",", ":")) + "\n")

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    try:
        msg = json.loads(raw)
    except Exception:
        continue
    if msg.get("type") == "user":
        emit({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "text", "text": "ok"}]}})
        emit({"type": "result", "subtype": "success", "is_error": False, "session_id": session})
"#;

const FAKE_CODEX: &str = r#"#!/usr/bin/env python3
import json, os, sys

if len(sys.argv) >= 3 and sys.argv[1] in ("archive", "unarchive"):
    subcmd, tid = sys.argv[1], sys.argv[2]
    home = os.getcwd()
    active_dir = os.path.join(home, ".codex", "sessions", "2026", "01", "01")
    arch_dir = os.path.join(home, ".codex", "archived_sessions")
    fname = f"rollout-2026-01-01T00-00-00-{tid}.jsonl"
    os.makedirs(active_dir, exist_ok=True)
    os.makedirs(arch_dir, exist_ok=True)
    if subcmd == "archive":
        src, dst = os.path.join(active_dir, fname), os.path.join(arch_dir, fname)
    else:
        src, dst = os.path.join(arch_dir, fname), os.path.join(active_dir, fname)
    if os.path.exists(src):
        os.replace(src, dst)
    sys.exit(0)

if len(sys.argv) < 2 or sys.argv[1] != "app-server":
    sys.exit(0)

cwd = os.getcwd()
home = os.path.dirname(cwd)
def p(name): return os.path.join(cwd, name)

thread_id = "01999999-1111-7111-8111-000000000001"
turn_seq = 0

def write_rollout(tid, thread_cwd, prompt_text):
    sessions_dir = os.path.join(home, ".codex", "sessions", "2026", "01", "01")
    os.makedirs(sessions_dir, exist_ok=True)
    path = os.path.join(sessions_dir, f"rollout-2026-01-01T00-00-00-{tid}.jsonl")
    now = "2026-01-01T00:00:00.000Z"
    if not os.path.exists(path):
        with open(path, "w", encoding="utf-8") as fp:
            fp.write(json.dumps({
                "timestamp": now,
                "type": "session_meta",
                "payload": {"id": tid, "cwd": thread_cwd, "timestamp": now}
            }) + "\n")
    with open(path, "a", encoding="utf-8") as fp:
        fp.write(json.dumps({
            "timestamp": now,
            "type": "response_item",
            "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": prompt_text}]}
        }) + "\n")
        fp.write(json.dumps({
            "timestamp": now,
            "type": "turn_context",
            "payload": {"model": "gpt-5.4", "effort": "medium"}
        }) + "\n")
        fp.write(json.dumps({
            "timestamp": now,
            "type": "response_item",
            "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "codex ok"}]}
        }) + "\n")
        fp.write(json.dumps({
            "timestamp": now,
            "type": "event_msg",
            "payload": {"type": "task_complete", "last_agent_message": "codex ok"}
        }) + "\n")

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    try:
        msg = json.loads(raw)
    except Exception:
        continue
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}
    with open(p("codex-rpc.jsonl"), "a", encoding="utf-8") as fp:
        fp.write(json.dumps({"pid": os.getpid(), "method": method, "params": params}) + "\n")
    if method == "initialize":
        emit({"id": req_id, "result": {"userAgent": "fake-codex/1.0"}})
    elif method == "thread/start":
        write_rollout(thread_id, params.get("cwd", cwd), "start")
        emit({"id": req_id, "result": {
            "thread": {"id": thread_id, "turns": []},
            "model": "gpt-5",
            "reasoningEffort": "medium",
            "sandbox": {"type": "workspaceWrite"}
        }})
    elif method == "thread/resume":
        tid = params.get("threadId", thread_id)
        emit({"id": req_id, "result": {
            "thread": {"id": tid, "turns": []},
            "model": "gpt-5",
            "reasoningEffort": "medium",
            "sandbox": {"type": "workspaceWrite"}
        }})
    elif method == "thread/archive":
        tid = params.get("threadId", thread_id)
        active_dir = os.path.join(home, ".codex", "sessions", "2026", "01", "01")
        arch_dir = os.path.join(home, ".codex", "archived_sessions")
        fname = f"rollout-2026-01-01T00-00-00-{tid}.jsonl"
        os.makedirs(arch_dir, exist_ok=True)
        src, dst = os.path.join(active_dir, fname), os.path.join(arch_dir, fname)
        if os.path.exists(src):
            os.replace(src, dst)
        emit({"id": req_id, "result": {}})
    elif method == "turn/start":
        turn_seq += 1
        tid = params.get("threadId", thread_id)
        turn_id = f"turn-{os.getpid()}-{turn_seq}"
        write_rollout(tid, cwd, "turn")
        emit({"id": req_id, "result": {"turn": {"id": turn_id, "status": "inProgress"}}})
        emit({"method": "turn/started", "params": {"threadId": tid, "turn": {"id": turn_id, "status": "inProgress"}}})
        emit({"method": "turn/completed", "params": {"threadId": tid, "turn": {"id": turn_id, "status": "completed"}}})
"#;

fn install_fake_acp_and_agy(home: &Path) -> (String, PathBuf) {
    let bin = home.join("fake-bin");
    std::fs::create_dir_all(&bin).expect("fake bin dir");

    let claude = bin.join("claude");
    std::fs::write(&claude, FAKE_CLAUDE).expect("write fake claude");
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).expect("chmod fake claude");

    let codex = bin.join("codex");
    std::fs::write(&codex, FAKE_CODEX).expect("write fake codex");
    std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).expect("chmod fake codex");

    let fake_acp = bin.join("fake-acp-agent");
    std::fs::write(&fake_acp, FAKE_AGENT).expect("write fake acp");
    std::fs::set_permissions(&fake_acp, std::fs::Permissions::from_mode(0o755)).expect("chmod fake acp");

    let agy_wrapper = bin.join("agy");
    let fake_json = serde_json::to_string(&fake_acp.to_string_lossy().to_string()).expect("fake path json");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, sys
from pathlib import Path

FAKE_AGENT = {fake_json}
args = sys.argv[1:]
if not args or args[0] != "acp":
    sys.exit(2)

with open(Path.cwd() / "agy-argv.jsonl", "a", encoding="utf-8") as fh:
    fh.write(json.dumps(args) + "\n")

out_args = ["--acp", "--stdio"]
if "--dangerously-skip-permissions" in args:
    out_args.append("--dangerously-skip-permissions")

os.execve(FAKE_AGENT, [FAKE_AGENT, *out_args], dict(os.environ))
"#
    );
    std::fs::write(&agy_wrapper, script).expect("write agy wrapper");
    std::fs::set_permissions(&agy_wrapper, std::fs::Permissions::from_mode(0o755)).expect("chmod agy wrapper");

    let current = std::env::var("PATH").unwrap_or_default();
    (format!("{}:{current}", bin.display()), fake_acp)
}

async fn setup_server(home: &Path) -> (common::Spawned, String, PathBuf) {
    let probe = Probe::start_at(home).await;
    let leader_dir = home.join("leader");
    std::fs::create_dir_all(&leader_dir).expect("leader dir");
    let managed = probe.managed_root();
    probe.seed_session(&managed, LEADER_ID, &leader_dir);
    let secret = probe.bus_secret().await;
    probe.stop().await;

    let (path_env, fake_acp) = install_fake_acp_and_agy(home);
    let token = droppen_drive::agents::mint_token_with_secret(&secret, DEFAULT_INSTANCE, Source::Claude, LEADER_ID);
    let server = common::spawn_server(home, DEFAULT_INSTANCE, &[("PATH", &path_env), ("DROPPEN_RESIDENT_IDLE_MS", "800")]).await;
    (server, token, fake_acp)
}

async fn wait_idle(addr: std::net::SocketAddr, source: &str, id: &str) -> Value {
    let path = format!("/api/sessions/{source}/{id}");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(12);
    loop {
        let (st, detail) = http_json(addr, "GET", &path, None, None).await;
        if st == 200 && detail["summary"]["resident"].is_null() {
            return detail;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "session {source}/{id} did not retire idle: {st} {detail}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Covers all three orderings for an ACP session (`yolo`):
/// 1. Archive -> pick `yolo` (both routes return 409; safe picks & model still 200).
/// 2. Archive/pick clash leaving `yolo` in `composer_prefs` -> unarchive clears it
///    so stored prefs, session detail (`cliChoice`), and next cold start are all safe.
/// 3. Unarchive -> pick `yolo` succeeds and applies on the next cold start.
#[tokio::test]
async fn acp_archived_permission_picks_across_archive_clash_and_unarchive() {
    let home = tempfile::tempdir().expect("tempdir");
    let _cleanup = CleanupGuard::new(home.path());
    let (server, token, fake_acp) = setup_server(home.path()).await;
    let ws = home.path().join("acp-ws");
    std::fs::create_dir_all(&ws).expect("acp ws");

    let (st, body) = http_json(
        server.addr,
        "PUT",
        "/api/acp/agents/yoloagent",
        None,
        Some(&json!({
            "name": "YoloAgent",
            "command": fake_acp.to_string_lossy(),
            "args": ["--acp", "--stdio"],
            "env": "FAKE_AGENT_EXTRA_MODES=yolo",
        })),
    )
    .await;
    assert_eq!(st, 200, "configure acp agent: {body}");

    let (st, created) = http_json(
        server.addr,
        "POST",
        "/api/sessions/new",
        None,
        Some(&json!({
            "source": "acp",
            "acpAgent": "yoloagent",
            "cwd": ws.to_string_lossy(),
            "permission": "default",
            "text": "acp initial turn",
        })),
    )
    .await;
    assert_eq!(st, 200, "start acp: {created}");
    let id = created["id"].as_str().expect("acp id").to_string();
    wait_idle(server.addr, "acp", &id).await;

    // 1. Archive -> pick `yolo` refused with 409 on both routes; safe picks & model still allowed.
    let (st, arch) = http_json(server.addr, "POST", &format!("/api/sessions/acp/{id}/archive"), None, None).await;
    assert_eq!(st, 200, "archive acp: {arch}");

    let (st, err_full) = http_json(
        server.addr,
        "PUT",
        &format!("/api/composer-prefs/acp/{id}"),
        None,
        Some(&json!({ "permission": "yolo" })),
    )
    .await;
    assert_eq!(st, 409, "archived ACP session must reject yolo: {err_full}");
    assert!(
        err_full["error"].as_str().unwrap_or_default().to_ascii_lowercase().contains("unarchive"),
        "409 error must mention unarchive: {err_full}"
    );

    let (st, err_only) = http_json(
        server.addr,
        "PUT",
        &format!("/api/composer-prefs/acp/{id}/session-only"),
        None,
        Some(&json!({ "permission": "yolo" })),
    )
    .await;
    assert_eq!(st, 409, "archived ACP session-only must reject yolo: {err_only}");
    assert!(
        err_only["error"].as_str().unwrap_or_default().to_ascii_lowercase().contains("unarchive"),
        "409 session-only error must mention unarchive: {err_only}"
    );

    let (_, pref_after_reject) = http_json(server.addr, "GET", &format!("/api/composer-prefs/acp/{id}"), None, None).await;
    assert_ne!(
        pref_after_reject["permission"].as_str(),
        Some("yolo"),
        "rejected pick must not persist yolo: {pref_after_reject}"
    );
    let (_, all_prefs) = http_json(server.addr, "GET", "/api/composer-prefs", None, None).await;
    assert_ne!(
        all_prefs["defaults"]["acp"]["permission"].as_str(),
        Some("yolo"),
        "rejected pick must not mutate acp default: {all_prefs}"
    );

    // Safe permission + model pick still succeeds on an archived session.
    let (st, safe_res) = http_json(
        server.addr,
        "PUT",
        &format!("/api/composer-prefs/acp/{id}/session-only"),
        None,
        Some(&json!({ "permission": "plan", "model": "m:neon" })),
    )
    .await;
    assert_eq!(st, 200, "safe pick on archived ACP session must succeed: {safe_res}");

    // 2. Simulate an archive/pick clash leaving `yolo` stored in composer-prefs
    //    while archived, then unarchive and verify all three read safe.
    let store = ComposerPrefsStore::new(Arc::new(Paths::new(home.path().to_path_buf())));
    store
        .update_session(
            Source::Acp,
            ModelRule::NAMED,
            &id,
            &ComposerChoice {
                permission: Optional(Some("yolo".into())),
                ..Default::default()
            },
        )
        .await
        .expect("seed clashed yolo");

    let (st, unarch) = http_json(
        server.addr,
        "POST",
        "/api/agents/sessions/unarchive",
        Some(&token),
        Some(&json!({ "target": format!("acp/{id}"), "reason": "verify safe restore" })),
    )
    .await;
    assert_eq!(st, 200, "unarchive acp: {unarch}");

    let (_, stored_after_unarch) = http_json(server.addr, "GET", &format!("/api/composer-prefs/acp/{id}"), None, None).await;
    assert!(
        stored_after_unarch["permission"].is_null(),
        "unarchive must clear clashed yolo from composer-prefs: {stored_after_unarch}"
    );
    assert_eq!(
        stored_after_unarch["model"].as_str(),
        Some("m:neon"),
        "unarchive must preserve non-permission picks: {stored_after_unarch}"
    );

    let (_, detail_after_unarch) = http_json(server.addr, "GET", &format!("/api/sessions/acp/{id}"), None, None).await;
    assert_ne!(
        detail_after_unarch["cliChoice"]["permission"].as_str(),
        Some("yolo"),
        "session detail must not show yolo after unarchive: {detail_after_unarch}"
    );

    let calls_before = std::fs::read_to_string(ws.join("agent-calls.jsonl")).unwrap_or_default().lines().count();
    let (st, send_res) = http_json(
        server.addr,
        "POST",
        &format!("/api/sessions/acp/{id}/message"),
        None,
        Some(&json!({ "text": "acp turn after unarchive" })),
    )
    .await;
    assert_eq!(st, 200, "send after unarchive: {send_res}");
    common::wait_for("acp turn 2 done", Duration::from_secs(10), || {
        std::fs::read_to_string(ws.join("agent-calls.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains("\"session/prompt\""))
            .count()
            >= 2
    })
    .await;
    let turn2_calls: Vec<Value> = std::fs::read_to_string(ws.join("agent-calls.jsonl"))
        .unwrap_or_default()
        .lines()
        .skip(calls_before)
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    assert!(
        !turn2_calls
            .iter()
            .any(|c| c["params"]["value"] == "yolo" || c["params"]["modeId"] == "yolo"),
        "cold resume after unarchive must NOT run in yolo: {turn2_calls:?}"
    );
    wait_idle(server.addr, "acp", &id).await;

    // 3. Unarchive -> pick `yolo` works normally and runs in `yolo`.
    let (st, repick) = http_json(
        server.addr,
        "PUT",
        &format!("/api/composer-prefs/acp/{id}"),
        None,
        Some(&json!({ "permission": "yolo" })),
    )
    .await;
    assert_eq!(st, 200, "pick yolo after unarchive: {repick}");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let (_, detail) = http_json(server.addr, "GET", &format!("/api/sessions/acp/{id}"), None, None).await;
        if detail["cliChoice"]["permission"] == "yolo" {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "offline yolo not reflected in detail: {detail}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let calls_before_yolo = std::fs::read_to_string(ws.join("agent-calls.jsonl")).unwrap_or_default().lines().count();
    let (st, _) = http_json(
        server.addr,
        "POST",
        &format!("/api/sessions/acp/{id}/message"),
        None,
        Some(&json!({ "text": "acp turn after repick yolo" })),
    )
    .await;
    assert_eq!(st, 200);
    common::wait_for("acp turn 3 done", Duration::from_secs(10), || {
        std::fs::read_to_string(ws.join("agent-calls.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains("\"session/prompt\""))
            .count()
            >= 3
    })
    .await;
    let turn3_calls: Vec<Value> = std::fs::read_to_string(ws.join("agent-calls.jsonl"))
        .unwrap_or_default()
        .lines()
        .skip(calls_before_yolo)
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    assert!(
        turn3_calls
            .iter()
            .any(|c| c["params"]["value"] == "yolo" || c["params"]["modeId"] == "yolo"),
        "post-unarchive yolo pick must take effect on cold resume: {turn3_calls:?}"
    );
    wait_idle(server.addr, "acp", &id).await;

    // 4. Two-file duplicate (both active and archived transcripts exist on disk):
    //    session is still active so picking `yolo` returns 200 and a refused
    //    unarchive does not clear the pick.
    let active_file = Paths::new(home.path().to_path_buf())
        .data_dir()
        .join("acp-sessions")
        .join("yoloagent")
        .join(format!("{id}.jsonl"));
    let dup_archived = active_file.with_file_name("archived").join(format!("{id}.jsonl"));
    std::fs::create_dir_all(dup_archived.parent().unwrap()).expect("dup archived dir");
    std::fs::write(&dup_archived, b"{\"type\":\"session\",\"id\":\"dup\"}\n").expect("seed dup archived");
    let (st, two_file_pick) = http_json(
        server.addr,
        "PUT",
        &format!("/api/composer-prefs/acp/{id}/session-only"),
        None,
        Some(&json!({ "permission": "yolo" })),
    )
    .await;
    assert_eq!(st, 200, "two-file session with active copy must still accept yolo: {two_file_pick}");
    let (st, dup_unarch) = http_json(
        server.addr,
        "POST",
        "/api/agents/sessions/unarchive",
        Some(&token),
        Some(&json!({ "target": format!("acp/{id}"), "reason": "duplicate" })),
    )
    .await;
    assert_eq!(st, 409, "unarchive on two-file session must be refused: {dup_unarch}");
    let (_, after_refused) = http_json(server.addr, "GET", &format!("/api/composer-prefs/acp/{id}"), None, None).await;
    assert_eq!(
        after_refused["permission"].as_str(),
        Some("yolo"),
        "refused unarchive on two-file session must preserve yolo: {after_refused}"
    );
}

/// Covers all three orderings for an Antigravity (`agy`) session (`turbo`):
/// 1. Archive -> pick `turbo` returns 409 on both routes; safe picks & model still 200.
/// 2. Archive/pick clash leaving `turbo` in `composer_prefs` -> unarchive clears it
///    so stored prefs, session detail (`cliChoice`), and next cold start are all safe.
/// 3. Unarchive -> pick `turbo` succeeds and spawns with `--dangerously-skip-permissions`.
#[tokio::test]
async fn agy_archived_permission_picks_across_archive_clash_and_unarchive() {
    let home = tempfile::tempdir().expect("tempdir");
    let _cleanup = CleanupGuard::new(home.path());
    let (server, token, _) = setup_server(home.path()).await;
    let ws = home.path().join("agy-ws");
    std::fs::create_dir_all(&ws).expect("agy ws");

    let (st, seed_body) = http_json(
        server.addr,
        "POST",
        "/api/accounts",
        None,
        Some(&json!({"label": "Local login", "kind": "local", "provider": "agy"})),
    )
    .await;
    assert!(st == 201 || st == 409, "seed agy local account: {st} {seed_body}");

    let (st, created) = http_json(
        server.addr,
        "POST",
        "/api/sessions/new",
        None,
        Some(&json!({
            "source": "agy",
            "cwd": ws.to_string_lossy(),
            "permission": "turbo",
            "model": "m:neon",
            "text": "agy initial turbo turn",
        })),
    )
    .await;
    assert_eq!(st, 200, "start agy: {created}");
    let id = created["id"].as_str().expect("agy id").to_string();
    wait_idle(server.addr, "agy", &id).await;

    // 1. Archive -> pick `turbo` refused with 409 on both routes; safe pick allowed.
    let (st, arch) = http_json(server.addr, "POST", &format!("/api/sessions/agy/{id}/archive"), None, None).await;
    assert_eq!(st, 200, "archive agy: {arch}");

    for path in [
        format!("/api/composer-prefs/agy/{id}"),
        format!("/api/composer-prefs/agy/{id}/session-only"),
    ] {
        let (st, err) = http_json(server.addr, "PUT", &path, None, Some(&json!({ "permission": "turbo" }))).await;
        assert_eq!(st, 409, "archived agy session must reject turbo on {path}: {err}");
        assert!(
            err["error"].as_str().unwrap_or_default().to_ascii_lowercase().contains("unarchive"),
            "409 error must mention unarchive on {path}: {err}"
        );
    }

    let (st, safe_res) = http_json(
        server.addr,
        "PUT",
        &format!("/api/composer-prefs/agy/{id}/session-only"),
        None,
        Some(&json!({ "permission": "default", "effort": "high" })),
    )
    .await;
    assert_eq!(st, 200, "safe pick on archived agy session must succeed: {safe_res}");

    // 2. Simulate an archive/pick clash leaving `turbo` in composer-prefs while
    //    archived, then unarchive and verify all three read safe.
    let store = ComposerPrefsStore::new(Arc::new(Paths::new(home.path().to_path_buf())));
    store
        .update_session(
            Source::Agy,
            ModelRule::NAMED,
            &id,
            &ComposerChoice {
                permission: Optional(Some("turbo".into())),
                ..Default::default()
            },
        )
        .await
        .expect("seed clashed turbo");

    let (st, unarch) = http_json(
        server.addr,
        "POST",
        "/api/agents/sessions/unarchive",
        Some(&token),
        Some(&json!({ "target": format!("agy/{id}"), "reason": "verify safe restore" })),
    )
    .await;
    assert_eq!(st, 200, "unarchive agy: {unarch}");

    let (_, stored_after_unarch) = http_json(server.addr, "GET", &format!("/api/composer-prefs/agy/{id}"), None, None).await;
    assert!(
        stored_after_unarch["permission"].is_null(),
        "unarchive must clear clashed turbo from composer-prefs: {stored_after_unarch}"
    );
    assert_eq!(stored_after_unarch["effort"].as_str(), Some("high"));

    let (_, detail_after_unarch) = http_json(server.addr, "GET", &format!("/api/sessions/agy/{id}"), None, None).await;
    assert_ne!(
        detail_after_unarch["cliChoice"]["permission"].as_str(),
        Some("turbo"),
        "session detail must not show turbo after unarchive: {detail_after_unarch}"
    );

    let spawns_before = std::fs::read_to_string(ws.join("agy-argv.jsonl")).unwrap_or_default().lines().count();
    let (st, send_res) = http_json(
        server.addr,
        "POST",
        &format!("/api/sessions/agy/{id}/message"),
        None,
        Some(&json!({ "text": "agy turn after unarchive" })),
    )
    .await;
    assert_eq!(st, 200, "send after unarchive: {send_res}");
    common::wait_for("agy cold spawn after unarchive", Duration::from_secs(10), || {
        std::fs::read_to_string(ws.join("agy-argv.jsonl")).unwrap_or_default().lines().count() > spawns_before
    })
    .await;
    let safe_spawns: Vec<Value> = std::fs::read_to_string(ws.join("agy-argv.jsonl"))
        .unwrap_or_default()
        .lines()
        .skip(spawns_before)
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    assert!(
        safe_spawns.iter().all(|argv| !argv
            .as_array()
            .is_some_and(|args| args.iter().any(|a| a == "--dangerously-skip-permissions"))),
        "cold resume after unarchive must NOT spawn agy with --dangerously-skip-permissions: {safe_spawns:?}"
    );
    wait_idle(server.addr, "agy", &id).await;

    // 3. Unarchive -> pick `turbo` works normally and spawns with `--dangerously-skip-permissions`.
    let (st, repick) = http_json(
        server.addr,
        "PUT",
        &format!("/api/composer-prefs/agy/{id}"),
        None,
        Some(&json!({ "permission": "turbo" })),
    )
    .await;
    assert_eq!(st, 200, "pick turbo after unarchive: {repick}");

    let spawns_before_turbo = std::fs::read_to_string(ws.join("agy-argv.jsonl")).unwrap_or_default().lines().count();
    let (st, _) = http_json(
        server.addr,
        "POST",
        &format!("/api/sessions/agy/{id}/message"),
        None,
        Some(&json!({ "text": "agy turn after repick turbo" })),
    )
    .await;
    assert_eq!(st, 200);
    common::wait_for("agy cold spawn with turbo", Duration::from_secs(10), || {
        std::fs::read_to_string(ws.join("agy-argv.jsonl")).unwrap_or_default().lines().count() > spawns_before_turbo
    })
    .await;
    let turbo_spawns: Vec<Value> = std::fs::read_to_string(ws.join("agy-argv.jsonl"))
        .unwrap_or_default()
        .lines()
        .skip(spawns_before_turbo)
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    assert!(
        turbo_spawns.iter().any(|argv| argv
            .as_array()
            .is_some_and(|args| args.iter().any(|a| a == "--dangerously-skip-permissions"))),
        "post-unarchive turbo pick must spawn agy with --dangerously-skip-permissions: {turbo_spawns:?}"
    );
}

/// End-to-end HTTP test for Claude Code (`bypassPermissions`):
/// 1. Archive -> pick `bypassPermissions` returns 409 on both routes; safe pick returns 200.
/// 2. Clashed `bypassPermissions` stored while archived -> unarchive clears it
///    so stored prefs and the next cold start are safe.
/// 3. Re-pick `bypassPermissions` after unarchive -> duplicate unarchive fails
///    without clearing it, and the next cold start uses `bypassPermissions`.
#[tokio::test]
async fn claude_archived_permission_picks_across_archive_clash_and_unarchive() {
    let home = tempfile::tempdir().expect("tempdir");
    let _cleanup = CleanupGuard::new(home.path());
    let (server, token, _) = setup_server(home.path()).await;
    let ws = home.path().join("claude-ws");
    std::fs::create_dir_all(&ws).expect("claude ws");

    let (st, created) = http_json(
        server.addr,
        "POST",
        "/api/sessions/new",
        None,
        Some(&json!({
            "source": "claude",
            "cwd": ws.to_string_lossy(),
            "permission": "bypassPermissions",
            "text": "claude initial bypass turn",
        })),
    )
    .await;
    assert_eq!(st, 200, "start claude: {created}");
    let id = created["id"].as_str().expect("claude id").to_string();
    wait_idle(server.addr, "claude", &id).await;

    let (st, arch) = http_json(server.addr, "POST", &format!("/api/sessions/claude/{id}/archive"), None, None).await;
    assert_eq!(st, 200, "archive claude: {arch}");

    // 1. Archive -> dangerous pick returns 409 on both routes; safe pick returns 200.
    for path in [
        format!("/api/composer-prefs/claude/{id}"),
        format!("/api/composer-prefs/claude/{id}/session-only"),
    ] {
        let (st, err) = http_json(server.addr, "PUT", &path, None, Some(&json!({ "permission": "bypassPermissions" }))).await;
        assert_eq!(st, 409, "archived claude must reject bypassPermissions on {path}: {err}");
        assert!(
            err["error"].as_str().unwrap_or_default().to_ascii_lowercase().contains("unarchive"),
            "409 error must mention unarchive on {path}: {err}"
        );
    }
    let (st, safe_res) = http_json(
        server.addr,
        "PUT",
        &format!("/api/composer-prefs/claude/{id}/session-only"),
        None,
        Some(&json!({ "permission": "plan" })),
    )
    .await;
    assert_eq!(st, 200, "safe pick on archived claude must succeed: {safe_res}");

    // 2. Simulate archive/pick clash leaving `bypassPermissions` stored while archived.
    let store = ComposerPrefsStore::new(Arc::new(Paths::new(home.path().to_path_buf())));
    store
        .update_session(
            Source::Claude,
            ModelRule::NAMED,
            &id,
            &ComposerChoice {
                permission: Optional(Some("bypassPermissions".into())),
                ..Default::default()
            },
        )
        .await
        .expect("seed clashed bypassPermissions");

    let (st, unarch) = http_json(
        server.addr,
        "POST",
        "/api/agents/sessions/unarchive",
        Some(&token),
        Some(&json!({ "target": format!("claude/{id}"), "reason": "verify safe restore" })),
    )
    .await;
    assert_eq!(st, 200, "unarchive claude: {unarch}");

    let (_, pref_after_unarch) = http_json(server.addr, "GET", &format!("/api/composer-prefs/claude/{id}"), None, None).await;
    assert!(
        pref_after_unarch["permission"].is_null(),
        "unarchive must clear clashed bypassPermissions: {pref_after_unarch}"
    );

    let argv_before = std::fs::read_to_string(ws.join("argv.txt")).unwrap_or_default().lines().count();
    let (st, send_res) = http_json(
        server.addr,
        "POST",
        &format!("/api/sessions/claude/{id}/message"),
        None,
        Some(&json!({ "text": "claude cold turn after unarchive" })),
    )
    .await;
    assert_eq!(st, 200, "send claude after unarchive: {send_res}");
    common::wait_for("claude cold spawn after unarchive", Duration::from_secs(10), || {
        std::fs::read_to_string(ws.join("argv.txt")).unwrap_or_default().lines().count() > argv_before
    })
    .await;
    let safe_argv: Vec<String> = std::fs::read_to_string(ws.join("argv.txt"))
        .unwrap_or_default()
        .lines()
        .skip(argv_before)
        .map(str::to_owned)
        .collect();
    assert!(
        safe_argv.iter().all(|line| !line.contains("bypassPermissions")),
        "post-unarchive Claude cold resume must NOT pass bypassPermissions: {safe_argv:?}"
    );
    wait_idle(server.addr, "claude", &id).await;

    // 3. Re-pick after unarchive, verify duplicate unarchive fails without clearing, and cold resume uses it.
    let (st, repick) = http_json(
        server.addr,
        "PUT",
        &format!("/api/composer-prefs/claude/{id}"),
        None,
        Some(&json!({ "permission": "bypassPermissions" })),
    )
    .await;
    assert_eq!(st, 200, "pick bypassPermissions after unarchive: {repick}");

    let (st, dup_err) = http_json(
        server.addr,
        "POST",
        "/api/agents/sessions/unarchive",
        Some(&token),
        Some(&json!({ "target": format!("claude/{id}"), "reason": "duplicate" })),
    )
    .await;
    assert_eq!(st, 409, "duplicate unarchive must fail: {dup_err}");
    let (_, after_dup) = http_json(server.addr, "GET", &format!("/api/composer-prefs/claude/{id}"), None, None).await;
    assert_eq!(
        after_dup["permission"].as_str(),
        Some("bypassPermissions"),
        "duplicate unarchive must not clear freshly picked bypassPermissions: {after_dup}"
    );

    let argv_before_bypass = std::fs::read_to_string(ws.join("argv.txt")).unwrap_or_default().lines().count();
    let (st, _) = http_json(
        server.addr,
        "POST",
        &format!("/api/sessions/claude/{id}/message"),
        None,
        Some(&json!({ "text": "claude turn after repick bypass" })),
    )
    .await;
    assert_eq!(st, 200);
    common::wait_for("claude cold spawn with bypass", Duration::from_secs(10), || {
        std::fs::read_to_string(ws.join("argv.txt")).unwrap_or_default().lines().count() > argv_before_bypass
    })
    .await;
    let bypass_argv: Vec<String> = std::fs::read_to_string(ws.join("argv.txt"))
        .unwrap_or_default()
        .lines()
        .skip(argv_before_bypass)
        .map(str::to_owned)
        .collect();
    assert!(
        bypass_argv.iter().any(|line| line.contains("bypassPermissions")),
        "post-unarchive bypassPermissions pick must take effect on cold resume: {bypass_argv:?}"
    );
}

/// End-to-end HTTP test for Codex (`bypass-all` / `danger-full-access`):
/// 1. Archive -> pick `bypass-all` returns 409 on both routes; safe pick returns 200.
/// 2. Clashed `bypass-all` stored while archived -> unarchive clears it
///    so stored prefs and the next cold start are safe (not `dangerFullAccess`).
/// 3. Re-pick `bypass-all` after unarchive -> duplicate unarchive fails
///    without clearing it, and the next cold start runs with `dangerFullAccess`.
#[tokio::test]
async fn codex_archived_permission_picks_across_archive_clash_and_unarchive() {
    let home = tempfile::tempdir().expect("tempdir");
    let _cleanup = CleanupGuard::new(home.path());
    let (server, token, _) = setup_server(home.path()).await;
    let ws = home.path().join("codex-ws");
    std::fs::create_dir_all(&ws).expect("codex ws");

    let (st, created) = http_json(
        server.addr,
        "POST",
        "/api/sessions/new",
        None,
        Some(&json!({
            "source": "codex",
            "cwd": ws.to_string_lossy(),
            "permission": "bypass-all",
            "text": "codex initial bypass turn",
        })),
    )
    .await;
    assert_eq!(st, 200, "start codex: {created}");
    let id = created["id"].as_str().expect("codex id").to_string();
    wait_idle(server.addr, "codex", &id).await;

    let (st, arch) = http_json(server.addr, "POST", &format!("/api/sessions/codex/{id}/archive"), None, None).await;
    assert_eq!(st, 200, "archive codex: {arch}");

    // 1. Archive -> dangerous pick returns 409 on both routes; safe pick returns 200.
    for path in [
        format!("/api/composer-prefs/codex/{id}"),
        format!("/api/composer-prefs/codex/{id}/session-only"),
    ] {
        let (st, err) = http_json(server.addr, "PUT", &path, None, Some(&json!({ "permission": "bypass-all" }))).await;
        assert_eq!(st, 409, "archived codex must reject bypass-all on {path}: {err}");
        assert!(
            err["error"].as_str().unwrap_or_default().to_ascii_lowercase().contains("unarchive"),
            "409 error must mention unarchive on {path}: {err}"
        );
    }
    let (st, safe_res) = http_json(
        server.addr,
        "PUT",
        &format!("/api/composer-prefs/codex/{id}/session-only"),
        None,
        Some(&json!({ "permission": "read-only" })),
    )
    .await;
    assert_eq!(st, 200, "safe pick on archived codex must succeed: {safe_res}");

    // 2. Simulate archive/pick clash leaving `bypass-all` stored while archived.
    let store = ComposerPrefsStore::new(Arc::new(Paths::new(home.path().to_path_buf())));
    store
        .update_session(
            Source::Codex,
            ModelRule::NAMED,
            &id,
            &ComposerChoice {
                permission: Optional(Some("bypass-all".into())),
                ..Default::default()
            },
        )
        .await
        .expect("seed clashed bypass-all");

    let (st, unarch) = http_json(
        server.addr,
        "POST",
        "/api/agents/sessions/unarchive",
        Some(&token),
        Some(&json!({ "target": format!("codex/{id}"), "reason": "verify safe restore" })),
    )
    .await;
    assert_eq!(st, 200, "unarchive codex: {unarch}");

    let (_, pref_after_unarch) = http_json(server.addr, "GET", &format!("/api/composer-prefs/codex/{id}"), None, None).await;
    assert!(
        pref_after_unarch["permission"].is_null(),
        "unarchive must clear clashed bypass-all: {pref_after_unarch}"
    );

    let rpcs_before = std::fs::read_to_string(ws.join("codex-rpc.jsonl")).unwrap_or_default().lines().count();
    let (st, send_res) = http_json(
        server.addr,
        "POST",
        &format!("/api/sessions/codex/{id}/message"),
        None,
        Some(&json!({ "text": "codex cold turn after unarchive" })),
    )
    .await;
    assert_eq!(st, 200, "send codex after unarchive: {send_res}");
    common::wait_for("codex turn 2 done", Duration::from_secs(10), || {
        std::fs::read_to_string(ws.join("codex-rpc.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains("\"turn/start\""))
            .count()
            >= 2
    })
    .await;
    let safe_turns: Vec<Value> = std::fs::read_to_string(ws.join("codex-rpc.jsonl"))
        .unwrap_or_default()
        .lines()
        .skip(rpcs_before)
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|r| r["method"] == "turn/start")
        .collect();
    assert!(!safe_turns.is_empty(), "expected codex turn/start after unarchive");
    assert!(
        safe_turns.iter().all(|r| r["params"]["sandboxPolicy"]["type"] != "dangerFullAccess"),
        "post-unarchive Codex cold resume must NOT run with dangerFullAccess: {safe_turns:?}"
    );
    wait_idle(server.addr, "codex", &id).await;

    // 3. Re-pick after unarchive, verify duplicate unarchive fails without clearing, and cold resume uses it.
    let (st, repick) = http_json(
        server.addr,
        "PUT",
        &format!("/api/composer-prefs/codex/{id}"),
        None,
        Some(&json!({ "permission": "bypass-all" })),
    )
    .await;
    assert_eq!(st, 200, "pick bypass-all after unarchive: {repick}");

    let (st, dup_err) = http_json(
        server.addr,
        "POST",
        "/api/agents/sessions/unarchive",
        Some(&token),
        Some(&json!({ "target": format!("codex/{id}"), "reason": "duplicate" })),
    )
    .await;
    assert_eq!(st, 409, "duplicate codex unarchive must fail: {dup_err}");
    let (_, after_dup) = http_json(server.addr, "GET", &format!("/api/composer-prefs/codex/{id}"), None, None).await;
    assert_eq!(
        after_dup["permission"].as_str(),
        Some("bypass-all"),
        "duplicate unarchive must not clear freshly picked bypass-all: {after_dup}"
    );

    let rpcs_before_bypass = std::fs::read_to_string(ws.join("codex-rpc.jsonl")).unwrap_or_default().lines().count();
    let (st, _) = http_json(
        server.addr,
        "POST",
        &format!("/api/sessions/codex/{id}/message"),
        None,
        Some(&json!({ "text": "codex turn after repick bypass" })),
    )
    .await;
    assert_eq!(st, 200);
    common::wait_for("codex turn 3 done", Duration::from_secs(10), || {
        std::fs::read_to_string(ws.join("codex-rpc.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains("\"turn/start\""))
            .count()
            >= 3
    })
    .await;
    let bypass_turns: Vec<Value> = std::fs::read_to_string(ws.join("codex-rpc.jsonl"))
        .unwrap_or_default()
        .lines()
        .skip(rpcs_before_bypass)
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|r| r["method"] == "turn/start")
        .collect();
    assert!(
        bypass_turns.iter().any(|r| r["params"]["sandboxPolicy"]["type"] == "dangerFullAccess"),
        "post-unarchive bypass-all pick must take effect on cold resume: {bypass_turns:?}"
    );
}
