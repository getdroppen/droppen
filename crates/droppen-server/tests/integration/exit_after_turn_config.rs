//! End-to-end tests for unified exit-after-turn configuration, pinned-session
//! exemption, Codex & ACP idle exit + cold resume, ACP Turbo cold-resume
//! consistency, and #770 N7 skipped-pick notices against a real standalone
//! `droppen-server` binary.

use crate::support;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use droppen_instance::instance::DEFAULT_INSTANCE;
use serde_json::{json, Value};
use support::{common, Probe};

const LEADER_ID: &str = "eeeeeeee-1111-4111-8111-eeeeeeeeeeee";

/// Minimal single-process Python fake `claude` for live prefs/pin E2E tests.
const SIMPLE_FAKE_CLAUDE: &str = r#"#!/usr/bin/env python3
import json, os, sys

cwd = os.getcwd()
def p(name): return os.path.join(cwd, name)

with open(p("argv.txt"), "a", encoding="utf-8") as fp:
    fp.write(" ".join(sys.argv[1:]) + "\n")
with open(p("pid.tmp"), "w", encoding="utf-8") as fp:
    fp.write(f"{os.getpid()}\n")
os.replace(p("pid.tmp"), p("pid.txt"))
with open(p("calls.txt"), "a", encoding="utf-8") as fp:
    fp.write("call\n")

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

# Write a minimal transcript under CLAUDE_CONFIG_DIR so Droppen discovers the session for pinning.
cfg_dir = os.environ.get("CLAUDE_CONFIG_DIR", "")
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
                "message": {"content": [{"type": "text", "text": "hello"}]}
            }) + "\n")

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    try:
        msg = json.loads(raw)
    except Exception:
        continue
    if msg.get("type") == "user":
        with open(p("prompts.txt"), "a", encoding="utf-8") as fp:
            fp.write(json.dumps(msg) + "\n")
        emit({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "text", "text": "ok"}]}})
        emit({"type": "result", "subtype": "success", "is_error": False, "session_id": session})
"#;

/// Minimal Python fake `codex` supporting `app-server` (`initialize`,
/// `initialized`, `thread/start`, `thread/resume`, `turn/start`) and writing a
/// rollout JSONL file so `GET /api/sessions` discovers the thread.
const SIMPLE_FAKE_CODEX: &str = r#"#!/usr/bin/env python3
import json, os, sys, time

if len(sys.argv) < 2 or sys.argv[1] != "app-server":
    sys.exit(0)

cwd = os.getcwd()
home = os.path.dirname(cwd)
def p(name): return os.path.join(cwd, name)

with open(p("codex-pid.tmp"), "w", encoding="utf-8") as fp:
    fp.write(f"{os.getpid()}\n")
os.replace(p("codex-pid.tmp"), p("codex-pid.txt"))
with open(p("codex-calls.txt"), "a", encoding="utf-8") as fp:
    fp.write("spawn\n")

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
    elif method == "turn/start":
        turn_seq += 1
        tid = params.get("threadId", thread_id)
        turn_id = f"turn-{os.getpid()}-{turn_seq}"
        write_rollout(tid, cwd, "turn")
        emit({"id": req_id, "result": {"turn": {"id": turn_id, "status": "inProgress"}}})
        emit({"method": "turn/started", "params": {"threadId": tid, "turn": {"id": turn_id, "status": "inProgress"}}})
        emit({"method": "turn/completed", "params": {"threadId": tid, "turn": {"id": turn_id, "status": "completed"}}})
"#;

struct CleanupGuard {
    paths: droppen_instance::paths::Paths,
}

impl CleanupGuard {
    fn new(home: &Path) -> Self {
        Self {
            paths: droppen_instance::paths::Paths::for_instance(home.to_path_buf(), DEFAULT_INSTANCE),
        }
    }
}

impl Drop for CleanupGuard {
    fn drop(&mut self) {
        let runs_path = self.paths.instance_dir().join("runs.json");
        if let Ok(raw) = std::fs::read_to_string(&runs_path) {
            if let Ok(Value::Array(records)) = serde_json::from_str::<Value>(&raw) {
                for rec in records {
                    let cli_pid = rec.get("cliPid").and_then(Value::as_u64).unwrap_or(0) as u32;
                    let shim_pid = rec.get("pid").and_then(Value::as_u64).unwrap_or(0) as u32;
                    unsafe {
                        if cli_pid > 1 {
                            libc::kill(-(cli_pid as libc::pid_t), libc::SIGKILL);
                            libc::kill(cli_pid as libc::pid_t, libc::SIGKILL);
                        }
                        if shim_pid > 1 {
                            libc::kill(shim_pid as libc::pid_t, libc::SIGKILL);
                        }
                    }
                }
            }
        }
    }
}

fn install_fake_bins(home: &Path) -> (String, PathBuf) {
    let bin = home.join("fake-bin");
    std::fs::create_dir_all(&bin).expect("fake bin dir");
    let claude = bin.join("claude");
    std::fs::write(&claude, SIMPLE_FAKE_CLAUDE).expect("write claude");
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).expect("chmod claude");

    let codex = bin.join("codex");
    std::fs::write(&codex, SIMPLE_FAKE_CODEX).expect("write codex");
    std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).expect("chmod codex");

    let fake_acp = bin.join("fake-acp-agent");
    std::fs::write(&fake_acp, include_str!("../support/fake_acp_agent.py")).expect("write fake acp");
    std::fs::set_permissions(&fake_acp, std::fs::Permissions::from_mode(0o755)).expect("chmod fake acp");

    let current = std::env::var("PATH").unwrap_or_default();
    (format!("{}:{current}", bin.display()), fake_acp)
}

async fn http_request(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<&str>,
) -> (u16, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(addr).await.expect("connect server");
    let auth = match token {
        Some(t) => format!("Authorization: Bearer {t}\r\n"),
        None => String::new(),
    };
    let payload = body.unwrap_or("");
    let content_headers = if body.is_some() {
        format!("Content-Type: application/json\r\nContent-Length: {}\r\n", payload.len())
    } else {
        "Content-Length: 0\r\n".to_string()
    };
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}{content_headers}Connection: close\r\n\r\n{payload}"
    );
    stream.write_all(req.as_bytes()).await.expect("write request");
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.expect("read response");
    let raw = String::from_utf8_lossy(&buf);
    let (head, resp_body) = raw.split_once("\r\n\r\n").expect("http split");
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .expect("http status");
    (status, resp_body.to_string())
}

async fn http_json(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<&Value>,
) -> (u16, Value) {
    let encoded = body.map(Value::to_string);
    let (status, raw) = http_request(addr, method, path, token, encoded.as_deref()).await;
    let json = serde_json::from_str(&raw).unwrap_or_else(|e| panic!("bad json ({status} {method} {path}): {e}: {raw}"));
    (status, json)
}

fn read_u32(path: &Path) -> u32 {
    std::fs::read_to_string(path)
        .expect("pid file")
        .trim()
        .parse()
        .expect("numeric pid")
}

/// 1. Live SQLite preferences (`GET/PUT /api/prefs`, NO env var — identical to
///    Desktop sidecar): default 60s, validation, `0` disables idle exit,
///    `keepPinnedAlive: "on"` exempts pinned sessions until unpinned, and
///    unpinning triggers clean retirement + cold `--resume`.
#[tokio::test]
async fn real_server_prefs_idle_exit_zero_custom_and_pinned_exemption() {
    let home = tempfile::tempdir().expect("tempdir");
    let _cleanup = CleanupGuard::new(home.path());
    let probe = Probe::start_at(home.path()).await;
    let leader_dir = home.path().join("leader");
    let ws = home.path().join("ws");
    std::fs::create_dir_all(&leader_dir).unwrap();
    std::fs::create_dir_all(&ws).unwrap();
    let managed = probe.managed_root();
    probe.seed_session(&managed, LEADER_ID, &leader_dir);
    let secret = probe.bus_secret().await;
    probe.stop().await;

    let (path_env, _) = install_fake_bins(home.path());
    let token = droppen_drive::agents::mint_token_with_secret(
        &secret,
        DEFAULT_INSTANCE,
        droppen_sessions::Source::Claude,
        LEADER_ID,
    );

    // Explicitly NO `DROPPEN_RESIDENT_IDLE_MS` env var — driven purely by DB prefs!
    let server = common::spawn_server(
        home.path(),
        DEFAULT_INSTANCE,
        &[("PATH", &path_env), ("DROPPEN_AGENT_STATUS_POLL_MS", "100")],
    )
    .await;

    // Defaults: idleExitSeconds == 60, keepPinnedAlive == "off".
    let (st, mut prefs) = http_json(server.addr, "GET", "/api/prefs", None, None).await;
    assert_eq!(st, 200);
    assert_eq!(prefs["idleExitSeconds"], 60);
    assert_eq!(prefs["keepPinnedAlive"], "off");

    // Out-of-range idleExitSeconds is rejected with 400.
    let mut bad = prefs.clone();
    bad["idleExitSeconds"] = json!(999_999);
    let (bad_st, _) = http_json(server.addr, "PUT", "/api/prefs", None, Some(&bad)).await;
    assert_eq!(bad_st, 400, "idleExitSeconds > 86400 must be rejected");

    // Set idleExitSeconds = 0 (disabled) and start a Claude session.
    prefs["idleExitSeconds"] = json!(0);
    let (st, _) = http_json(server.addr, "PUT", "/api/prefs", None, Some(&prefs)).await;
    assert_eq!(st, 200);

    let (st, started) = http_json(
        server.addr,
        "POST",
        "/api/agents/sessions",
        Some(&token),
        Some(&json!({
            "source": "claude",
            "cwd": ws.to_string_lossy(),
            "initialPrompt": "hello from prefs test",
            "reportTo": format!("claude/{LEADER_ID}"),
        })),
    )
    .await;
    assert_eq!(st, 200, "start claude: {started}");
    let session_id = started["id"].as_str().expect("id").to_string();
    common::wait_for("claude pid", Duration::from_secs(10), || ws.join("pid.txt").exists()).await;
    let pid1 = read_u32(&ws.join("pid.txt"));
    common::seed_transcript(
        &managed,
        "-ws",
        &session_id,
        &[
            json!({
                "type": "user",
                "cwd": ws.to_string_lossy(),
                "timestamp": "2026-01-01T00:00:00.000Z",
                "message": {"role": "user", "content": "hello from prefs test"},
            }),
            json!({
                "type": "assistant",
                "cwd": ws.to_string_lossy(),
                "timestamp": "2026-01-01T00:00:01.000Z",
                "message": {"role": "assistant", "content": [{"type": "text", "text": "ok"}]},
            }),
        ],
    );

    // Wait 2.2s: with idleExitSeconds == 0, process must stay alive.
    tokio::time::sleep(Duration::from_millis(2200)).await;
    assert!(droppen_base::procs::alive(pid1), "idleExitSeconds=0 must keep resident alive");

    // Now set idleExitSeconds = 1 + keepPinnedAlive = "on" AND pin the session.
    let (st, _) = http_json(
        server.addr,
        "PUT",
        &format!("/api/sessions/claude/{session_id}/pin"),
        None,
        Some(&json!({ "pinned": true })),
    )
    .await;
    assert_eq!(st, 200, "pin session");
    prefs["idleExitSeconds"] = json!(1);
    prefs["keepPinnedAlive"] = json!("on");
    let (st, _) = http_json(server.addr, "PUT", "/api/prefs", None, Some(&prefs)).await;
    assert_eq!(st, 200);

    // Wait 2.5s: pinned session must remain alive past 2x grace.
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(
        droppen_base::procs::alive(pid1),
        "keepPinnedAlive=on must keep pinned session alive past idleExitSeconds=1"
    );

    // Unpin the session: live driver must pick up the change and retire cleanly!
    let (st, _) = http_json(
        server.addr,
        "PUT",
        &format!("/api/sessions/claude/{session_id}/pin"),
        None,
        Some(&json!({ "pinned": false })),
    )
    .await;
    assert_eq!(st, 200, "unpin session");

    common::wait_for("unpinned claude retires", Duration::from_secs(10), || {
        !droppen_base::procs::alive(pid1)
    })
    .await;

    // Leader must have received ZERO `exit` status receipts.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let leader_prompts = std::fs::read_to_string(leader_dir.join("prompts.txt")).unwrap_or_default();
    assert!(
        !leader_prompts.contains("event=\"exit\""),
        "idle exit must emit zero exit receipts: {leader_prompts}"
    );

    // Follow-up message cold-resumes with a new PID.
    let (st, _) = http_json(
        server.addr,
        "POST",
        "/api/agents/send",
        Some(&token),
        Some(&json!({
            "target": format!("claude/{session_id}"),
            "message": "cold resume after unpin",
        })),
    )
    .await;
    assert_eq!(st, 200);
    common::wait_for("claude cold resumed", Duration::from_secs(10), || {
        ws.join("pid.txt").exists() && read_u32(&ws.join("pid.txt")) != pid1
    })
    .await;

    server.kill();
}

/// 2. Codex unified exit-after-turn: warm reuse within grace (same PID),
///    graceful idle retirement after `idleExitSeconds` (no env var), ZERO `exit`
///    status receipts, UI status `"idle"`, and cold `thread/resume` preserving
///    persisted `full-access` (`dangerFullAccess`) permission.
#[tokio::test]
async fn real_server_codex_idle_exit_cold_resume_zero_exit_receipts_and_ui_idle() {
    let home = tempfile::tempdir().expect("tempdir");
    let _cleanup = CleanupGuard::new(home.path());
    let probe = Probe::start_at(home.path()).await;
    let leader_dir = home.path().join("leader");
    let ws = home.path().join("codex-ws");
    std::fs::create_dir_all(&leader_dir).unwrap();
    std::fs::create_dir_all(&ws).unwrap();
    let managed = probe.managed_root();
    probe.seed_session(&managed, LEADER_ID, &leader_dir);
    let secret = probe.bus_secret().await;
    probe.stop().await;

    let (path_env, _) = install_fake_bins(home.path());
    let token = droppen_drive::agents::mint_token_with_secret(
        &secret,
        DEFAULT_INSTANCE,
        droppen_sessions::Source::Claude,
        LEADER_ID,
    );

    let server = common::spawn_server(
        home.path(),
        DEFAULT_INSTANCE,
        &[("PATH", &path_env), ("DROPPEN_AGENT_STATUS_POLL_MS", "100")],
    )
    .await;

    // Configure 5s idle grace during warm-reuse check, then live-shorten to 1s.
    let (_, mut prefs) = http_json(server.addr, "GET", "/api/prefs", None, None).await;
    prefs["idleExitSeconds"] = json!(5);
    let (st, _) = http_json(server.addr, "PUT", "/api/prefs", None, Some(&prefs)).await;
    assert_eq!(st, 200);

    // Start Codex session with explicit `full-access` permission.
    let (st, started) = http_json(
        server.addr,
        "POST",
        "/api/agents/sessions",
        Some(&token),
        Some(&json!({
            "source": "codex",
            "cwd": ws.to_string_lossy(),
            "permission": "full-access",
            "initialPrompt": "codex turn 1",
            "reportTo": format!("claude/{LEADER_ID}"),
        })),
    )
    .await;
    assert_eq!(st, 200, "start codex: {started}");
    let session_id = started["id"].as_str().expect("id").to_string();
    common::wait_for("codex pid", Duration::from_secs(10), || ws.join("codex-pid.txt").exists()).await;
    let pid1 = read_u32(&ws.join("codex-pid.txt"));

    // Send Turn 2 immediately within grace: must reuse warm process (same PID).
    let (st, _) = http_json(
        server.addr,
        "POST",
        "/api/agents/send",
        Some(&token),
        Some(&json!({
            "target": format!("codex/{session_id}"),
            "message": "codex warm turn 2",
        })),
    )
    .await;
    assert_eq!(st, 200);
    common::wait_for("codex turn 2 processed", Duration::from_secs(10), || {
        std::fs::read_to_string(ws.join("codex-rpc.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains("\"turn/start\""))
            .count()
            >= 2
    })
    .await;
    assert_eq!(read_u32(&ws.join("codex-pid.txt")), pid1, "warm turn must reuse same Codex PID");

    // Live-shorten grace to 1s via Settings API: Codex app-server must exit cleanly!
    prefs["idleExitSeconds"] = json!(1);
    let (st, _) = http_json(server.addr, "PUT", "/api/prefs", None, Some(&prefs)).await;
    assert_eq!(st, 200);
    common::wait_for("codex idle exits", Duration::from_secs(12), || {
        !droppen_base::procs::alive(pid1)
    })
    .await;

    // Verify ZERO `exit` status receipts and UI status is idle (not running/error).
    tokio::time::sleep(Duration::from_millis(300)).await;
    let leader_prompts = std::fs::read_to_string(leader_dir.join("prompts.txt")).unwrap_or_default();
    assert!(
        !leader_prompts.contains("event=\"exit\""),
        "Codex idle exit must emit zero exit receipts: {leader_prompts}"
    );
    let (st, sessions_list) = http_json(server.addr, "GET", "/api/sessions", None, None).await;
    assert_eq!(st, 200);
    let codex_row = sessions_list["sessions"]
        .as_array()
        .expect("sessions")
        .iter()
        .find(|s| s["id"].as_str() == Some(session_id.as_str()))
        .expect("codex session in list");
    assert!(
        matches!(codex_row["status"].as_str(), Some("waiting" | "idle")),
        "retired Codex row must report idle/waiting status: {codex_row}"
    );
    assert_eq!(codex_row["activity"], "idle", "retired Codex row must report activity idle: {codex_row}");
    assert!(codex_row["resident"].is_null(), "retired Codex row must have no live resident: {codex_row}");

    // Send Turn 3 without explicit permission: cold `thread/resume` starts new PID and keeps `dangerFullAccess`!
    let (st, _) = http_json(
        server.addr,
        "POST",
        "/api/agents/send",
        Some(&token),
        Some(&json!({
            "target": format!("codex/{session_id}"),
            "message": "codex cold resume turn 3",
        })),
    )
    .await;
    assert_eq!(st, 200);
    common::wait_for("codex cold resumed", Duration::from_secs(10), || {
        ws.join("codex-pid.txt").exists() && read_u32(&ws.join("codex-pid.txt")) != pid1
    })
    .await;
    common::wait_for("codex turn 3 rpc logged", Duration::from_secs(10), || {
        std::fs::read_to_string(ws.join("codex-rpc.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains("\"turn/start\""))
            .count()
            >= 3
    })
    .await;
    let rpcs: Vec<Value> = std::fs::read_to_string(ws.join("codex-rpc.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    assert!(
        rpcs.iter().any(|r| r["method"] == "thread/resume"),
        "cold reopen must issue thread/resume: {rpcs:?}"
    );
    let last_turn = rpcs
        .iter()
        .rev()
        .find(|r| r["method"] == "turn/start")
        .expect("turn 3");
    assert_eq!(
        last_turn["params"]["sandboxPolicy"]["type"], "dangerFullAccess",
        "cold resume must preserve explicitly chosen full-access mode: {last_turn}"
    );

    server.kill();
}

/// 3. ACP unified exit-after-turn + Turbo cold-resume consistency + offline
///    manual Turbo-off + archive clearing Turbo + #770 N7 skipped-pick notice.
#[tokio::test]
async fn real_server_acp_idle_exit_turbo_cold_resume_ui_parity_archive_and_n7_notice() {
    let home = tempfile::tempdir().expect("tempdir");
    let _cleanup = CleanupGuard::new(home.path());
    let probe = Probe::start_at(home.path()).await;
    let leader_dir = home.path().join("leader");
    let ws = home.path().join("acp-ws");
    std::fs::create_dir_all(&leader_dir).unwrap();
    std::fs::create_dir_all(&ws).unwrap();
    let managed = probe.managed_root();
    probe.seed_session(&managed, LEADER_ID, &leader_dir);
    let secret = probe.bus_secret().await;
    probe.stop().await;

    let (path_env, fake_acp) = install_fake_bins(home.path());
    let argv_log = ws.join("agy-spawns.jsonl");
    let agy_bin = home.path().join("fake-bin/agy");
    let agy_wrapper = format!(
        "#!/bin/sh\nprintf '%s\\t%s\\n' \"$$\" \"$*\" >> \"{}\"\nexec \"{}\" \"$@\"\n",
        argv_log.display(),
        fake_acp.display(),
    );
    std::fs::write(&agy_bin, agy_wrapper).expect("write agy");
    std::fs::set_permissions(&agy_bin, std::fs::Permissions::from_mode(0o755)).expect("chmod agy");

    let token = droppen_drive::agents::mint_token_with_secret(
        &secret,
        DEFAULT_INSTANCE,
        droppen_sessions::Source::Claude,
        LEADER_ID,
    );

    let server = common::spawn_server(
        home.path(),
        DEFAULT_INSTANCE,
        &[("PATH", &path_env), ("DROPPEN_AGENT_STATUS_POLL_MS", "100")],
    )
    .await;

    // Configure 1s idle grace via live Settings API + register fake `agy`.
    let (_, mut prefs) = http_json(server.addr, "GET", "/api/prefs", None, None).await;
    prefs["idleExitSeconds"] = json!(1);
    let (st, _) = http_json(server.addr, "PUT", "/api/prefs", None, Some(&prefs)).await;
    assert_eq!(st, 200);

    let (st, _) = http_json(
        server.addr,
        "PUT",
        "/api/acp/agents/agy",
        None,
        Some(&json!({
            "name": "Antigravity",
            "command": agy_bin.to_string_lossy(),
            "args": ["--acp", "--stdio"],
            "env": "",
        })),
    )
    .await;
    assert_eq!(st, 200, "register agy");

    // 1. Start ACP session with Turbo ON.
    let (st, started) = http_json(
        server.addr,
        "POST",
        "/api/agents/sessions",
        Some(&token),
        Some(&json!({
            "source": "acp",
            "acpAgent": "agy",
            "cwd": ws.to_string_lossy(),
            "permission": "turbo",
            "initialPrompt": "acp turbo turn 1",
            "reportTo": format!("claude/{LEADER_ID}"),
        })),
    )
    .await;
    assert_eq!(st, 200, "start acp: {started}");
    let session_id = started["id"].as_str().expect("id").to_string();

    let read_spawns = || -> Vec<(u32, String)> {
        std::fs::read_to_string(&argv_log)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| {
                let (pid, argv) = line.split_once('\t')?;
                Some((pid.parse::<u32>().ok()?, argv.to_string()))
            })
            .collect()
    };
    common::wait_for("acp spawn 1", Duration::from_secs(10), || !read_spawns().is_empty()).await;
    let (pid1, argv1) = read_spawns()[0].clone();
    assert!(argv1.contains("--dangerously-skip-permissions"), "spawn 1 argv: {argv1}");

    // 2. Wait for idle exit after 1s grace.
    common::wait_for("acp idle exits", Duration::from_secs(12), || {
        !droppen_base::procs::alive(pid1)
    })
    .await;

    // ZERO `exit` receipts + UI status idle + cliChoice STILL says Turbo ON!
    tokio::time::sleep(Duration::from_millis(300)).await;
    let leader_prompts = std::fs::read_to_string(leader_dir.join("prompts.txt")).unwrap_or_default();
    assert!(
        !leader_prompts.contains("event=\"exit\""),
        "ACP idle exit must emit zero exit receipts: {leader_prompts}"
    );
    let (st, detail_offline) = http_json(
        server.addr,
        "GET",
        &format!("/api/sessions/acp/{session_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(
        detail_offline["cliChoice"]["permission"], "turbo",
        "offline UI must keep Turbo ON after idle exit: {detail_offline}"
    );
    assert_eq!(detail_offline["summary"]["status"], "idle");
    assert_eq!(detail_offline["summary"]["activity"], "idle");

    // 3. Cold resume via bus (NO explicit permission) -> restores Turbo WITHOUT duplicating banner!
    let (st, _) = http_json(
        server.addr,
        "POST",
        "/api/agents/send",
        Some(&token),
        Some(&json!({
            "target": format!("acp/{session_id}"),
            "message": "acp cold resume turn 2",
        })),
    )
    .await;
    assert_eq!(st, 200);
    common::wait_for("acp spawn 2", Duration::from_secs(10), || read_spawns().len() >= 2).await;
    let (pid2, argv2) = read_spawns()[1].clone();
    assert_ne!(pid2, pid1);
    assert!(
        argv2.contains("--dangerously-skip-permissions"),
        "cold resume must restore Turbo skip flag: {argv2}"
    );
    common::wait_for("acp spawn 2 exits idle", Duration::from_secs(12), || {
        !droppen_base::procs::alive(pid2)
    })
    .await;
    let (_, detail_after_resume) = http_json(
        server.addr,
        "GET",
        &format!("/api/sessions/acp/{session_id}"),
        None,
        None,
    )
    .await;
    let turbo_on_count = detail_after_resume["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter(|i| i["turbo"]["on"] == true)
        .count();
    assert_eq!(turbo_on_count, 1, "seamless Turbo cold resume must not duplicate Turbo-on banner");

    // 4. Offline manual switch out of Turbo updates transcript immediately.
    let (st, _) = http_json(
        server.addr,
        "PUT",
        &format!("/api/composer-prefs/acp/{session_id}"),
        None,
        Some(&json!({ "permission": "default" })),
    )
    .await;
    assert_eq!(st, 200);
    common::wait_for("offline turbo off recorded", Duration::from_secs(5), || {
        let dir = home.path().join(".local/share/remote-hand/instances/default/acp-sessions/agy");
        let file = dir.join(format!("{session_id}.jsonl"));
        std::fs::read_to_string(file)
            .unwrap_or_default()
            .contains("\"permission\":\"default\"")
    })
    .await;

    // 5. Turn Turbo back on, run Turn 3, idle exit, then archive -> unarchive -> Turn 4 has Turbo OFF!
    let (st, _) = http_json(
        server.addr,
        "PUT",
        &format!("/api/composer-prefs/acp/{session_id}"),
        None,
        Some(&json!({ "permission": "turbo" })),
    )
    .await;
    assert_eq!(st, 200);
    let (st, _) = http_json(
        server.addr,
        "POST",
        "/api/agents/send",
        Some(&token),
        Some(&json!({
            "target": format!("acp/{session_id}"),
            "message": "acp turn 3 before archive",
        })),
    )
    .await;
    assert_eq!(st, 200);
    common::wait_for("acp spawn 3", Duration::from_secs(10), || read_spawns().len() >= 3).await;
    let (pid3, argv3) = read_spawns()[2].clone();
    assert!(argv3.contains("--dangerously-skip-permissions"));
    common::wait_for("acp spawn 3 exits idle", Duration::from_secs(12), || {
        !droppen_base::procs::alive(pid3)
    })
    .await;

    let (st, _) = http_json(
        server.addr,
        "POST",
        &format!("/api/sessions/acp/{session_id}/archive"),
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "archive acp");
    let (st, unarch) = http_json(
        server.addr,
        "POST",
        "/api/agents/sessions/unarchive",
        Some(&token),
        Some(&json!({ "target": format!("acp/{session_id}") })),
    )
    .await;
    assert_eq!(st, 200, "unarchive acp: {unarch}");

    // Also seed a stale model pick to verify #770 N7 user-visible notice on cold resume!
    let (st, _) = http_json(
        server.addr,
        "PUT",
        &format!("/api/composer-prefs/acp/{session_id}"),
        None,
        Some(&json!({ "model": "removed-model-v0" })),
    )
    .await;
    assert_eq!(st, 200);

    let (st, _) = http_json(
        server.addr,
        "POST",
        "/api/agents/send",
        Some(&token),
        Some(&json!({
            "target": format!("acp/{session_id}"),
            "message": "acp turn 4 after unarchive",
        })),
    )
    .await;
    assert_eq!(st, 200);
    common::wait_for("acp spawn 4", Duration::from_secs(10), || read_spawns().len() >= 4).await;
    let (_pid4, argv4) = read_spawns()[3].clone();
    assert!(
        !argv4.contains("--dangerously-skip-permissions"),
        "archiving must clear Turbo so post-unarchive cold resume starts without skip flag: {argv4}"
    );

    let (_, detail_final) = http_json(
        server.addr,
        "GET",
        &format!("/api/sessions/acp/{session_id}"),
        None,
        None,
    )
    .await;
    assert!(
        detail_final["items"]
            .as_array()
            .expect("items")
            .iter()
            .any(|i| i["role"] == "system" && i["text"].as_str().is_some_and(|t| t.contains("removed-model-v0"))),
        "N7: skipped stale model must surface as a visible system notice in transcript: {}",
        detail_final["items"]
    );

    server.kill();
}
