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
import json, os, sys, time

cwd = os.getcwd()
def p(name): return os.path.join(cwd, name)

# Write `pid.txt` atomically BEFORE appending `argv.txt` so callers polling
# `argv.txt` line count can never read the previous spawn's exited PID.
with open(p("pid.tmp"), "w", encoding="utf-8") as fp:
    fp.write(f"{os.getpid()}\n")
os.replace(p("pid.tmp"), p("pid.txt"))
with open(p("argv.txt"), "a", encoding="utf-8") as fp:
    fp.write(" ".join(sys.argv[1:]) + "\n")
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

# Write a minimal transcript under CLAUDE_CONFIG_DIR (or <test-home>/.claude) so Droppen discovers the session.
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
        with open(p("prompts.txt"), "a", encoding="utf-8") as fp:
            fp.write(json.dumps(msg) + "\n")
        content = msg.get("message", {}).get("content", "")
        text = content if isinstance(content, str) else json.dumps(content)
        if "self-switch-bypass" in text and cfg_dir and session:
            proj_dir = os.path.join(cfg_dir, "projects", "-ws")
            os.makedirs(proj_dir, exist_ok=True)
            tpath = os.path.join(proj_dir, f"{session}.jsonl")
            with open(tpath, "a", encoding="utf-8") as fp:
                fp.write(json.dumps({
                    "type": "user",
                    "cwd": cwd,
                    "permissionMode": "bypassPermissions",
                    "timestamp": "2026-01-01T00:00:05.000Z",
                    "message": {"role": "user", "content": "agent self-switched"}
                }, separators=(",", ":")) + "\n")
        if "hold-turn" in text:
            with open(p("holding-turn.txt"), "w", encoding="utf-8") as fp:
                fp.write(f"{os.getpid()}\n")
            time.sleep(30)
        emit({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "text", "text": "ok"}]}})
        emit({"type": "result", "subtype": "success", "is_error": False, "session_id": session})

if os.path.exists(p("exit-hold")):
    with open(p("exit-holding.txt"), "w", encoding="utf-8") as fp:
        fp.write(f"{os.getpid()}\n")
    time.sleep(0.4)
"#;

/// Minimal Python fake `codex` supporting `app-server` (`initialize`,
/// `initialized`, `thread/start`, `thread/resume`, `turn/start`) and writing a
/// rollout JSONL file so `GET /api/sessions` discovers the thread.
const SIMPLE_FAKE_CODEX: &str = r#"#!/usr/bin/env python3
import json, os, sys, time

if len(sys.argv) >= 3 and sys.argv[1] in ("archive", "unarchive"):
    subcmd, tid = sys.argv[1], sys.argv[2]
    # `run_codex_archive_cli` sets `current_dir(&paths.home)`.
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

with open(p("codex-pid.tmp"), "w", encoding="utf-8") as fp:
    fp.write(f"{os.getpid()}\n")
os.replace(p("codex-pid.tmp"), p("codex-pid.txt"))
with open(p("codex-calls.txt"), "a", encoding="utf-8") as fp:
    fp.write("spawn\n")

def next_thread_id():
    seq_path = p("codex-thread-seq.txt")
    seq = 1
    if os.path.exists(seq_path):
        try:
            seq = int(open(seq_path).read().strip()) + 1
        except Exception:
            seq = 1
    with open(seq_path, "w", encoding="utf-8") as fp:
        fp.write(str(seq))
    return f"01999999-1111-7111-8111-{seq:012d}"

thread_id = "01999999-1111-7111-8111-000000000001"
turn_seq = 0

def write_rollout(tid, thread_cwd, prompt_text, self_switch_danger=False):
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
    turn_ctx = {"model": "gpt-5.4", "effort": "medium"}
    if self_switch_danger:
        turn_ctx["sandbox_policy"] = {"type": "danger-full-access"}
        turn_ctx["approval_policy"] = "never"
    with open(path, "a", encoding="utf-8") as fp:
        fp.write(json.dumps({
            "timestamp": now,
            "type": "response_item",
            "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": prompt_text}]}
        }) + "\n")
        fp.write(json.dumps({
            "timestamp": now,
            "type": "turn_context",
            "payload": turn_ctx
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
        thread_id = next_thread_id()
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
        raw_input = json.dumps(params.get("input", []))
        self_switch = "self-switch-danger" in raw_input
        write_rollout(tid, cwd, "turn", self_switch_danger=self_switch)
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

/// Read unescaped user prompt texts logged by `SIMPLE_FAKE_CLAUDE` into `prompts.txt`.
fn read_prompt_texts(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("prompts.txt"))
        .unwrap_or_default()
        .lines()
        .map(|line| {
            serde_json::from_str::<Value>(line)
                .ok()
                .and_then(|v| {
                    let content = &v["message"]["content"];
                    if let Some(s) = content.as_str() {
                        Some(s.to_string())
                    } else if let Some(arr) = content.as_array() {
                        Some(
                            arr.iter()
                                .filter_map(|b| b["text"].as_str())
                                .collect::<Vec<_>>()
                                .join("\n"),
                        )
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| line.to_string())
        })
        .collect::<Vec<_>>()
        .join("\n---\n")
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

    // Defaults: idleExitSeconds == 60, keepPinnedAlive == "off", no env override.
    let (st, mut prefs) = http_json(server.addr, "GET", "/api/prefs", None, None).await;
    assert_eq!(st, 200);
    assert_eq!(prefs["idleExitSeconds"], 60);
    assert_eq!(prefs["keepPinnedAlive"], "off");
    assert!(prefs.get("idleExitOverrideMs").is_none() || prefs["idleExitOverrideMs"].is_null());

    // L6: Out-of-range idleExitSeconds (`1..=9` and `> 86400`) are rejected with 400.
    for invalid in [1, 5, 9, 999_999] {
        let mut bad = prefs.clone();
        bad["idleExitSeconds"] = json!(invalid);
        let (bad_st, _) = http_json(server.addr, "PUT", "/api/prefs", None, Some(&bad)).await;
        assert_eq!(bad_st, 400, "idleExitSeconds={invalid} must be rejected");
    }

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

    // Now set idleExitSeconds = 10 (real DB-driven minimum, NO env var!) + keepPinnedAlive = "on" AND pin the session.
    let (st, _) = http_json(
        server.addr,
        "PUT",
        &format!("/api/sessions/claude/{session_id}/pin"),
        None,
        Some(&json!({ "pinned": true })),
    )
    .await;
    assert_eq!(st, 200, "pin session");
    prefs["idleExitSeconds"] = json!(10);
    prefs["keepPinnedAlive"] = json!("on");
    let (st, _) = http_json(server.addr, "PUT", "/api/prefs", None, Some(&prefs)).await;
    assert_eq!(st, 200);

    // Wait past the 10s DB grace: pinned session must remain alive AND Leader must have
    // received the real `turn_end` status receipt (proving status receipt delivery is live!).
    common::wait_for("leader received turn_end receipt", Duration::from_secs(12), || {
        read_prompt_texts(&leader_dir).contains("event=\"turn_end\"")
    })
    .await;
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert!(
        droppen_base::procs::alive(pid1),
        "keepPinnedAlive=on must keep pinned session alive past real DB idleExitSeconds=10"
    );

    // Unpin the session: live driver wakes via watch channel (without resetting idle_since)
    // and retires immediately because idle_since is already > 10s ago!
    let (st, _) = http_json(
        server.addr,
        "PUT",
        &format!("/api/sessions/claude/{session_id}/pin"),
        None,
        Some(&json!({ "pinned": false })),
    )
    .await;
    assert_eq!(st, 200, "unpin session");

    common::wait_for("unpinned claude retires immediately from DB pref", Duration::from_secs(5), || {
        !droppen_base::procs::alive(pid1)
    })
    .await;

    // Leader must have received ZERO `exit` or `error` status receipts on clean idle retirement.
    tokio::time::sleep(Duration::from_millis(400)).await;
    let leader_prompts = read_prompt_texts(&leader_dir);
    assert!(
        leader_prompts.contains("event=\"turn_end\""),
        "positive control: leader must have received turn_end receipt: {leader_prompts}"
    );
    assert!(
        !leader_prompts.contains("event=\"exit\"") && !leader_prompts.contains("event=\"error\""),
        "idle exit must emit zero exit/error receipts: {leader_prompts}"
    );

    // Follow-up message cold-resumes with a new PID (`hold-turn`), then SIGKILL it mid-turn
    // as a positive crash control proving Leader DOES receive an abnormal death receipt
    // (`event="error"` with `error="process_exit"`, or `event="exit"`) on real crashes!
    let (st, _) = http_json(
        server.addr,
        "POST",
        "/api/agents/send",
        Some(&token),
        Some(&json!({
            "target": format!("claude/{session_id}"),
            "message": "cold resume hold-turn for crash control",
        })),
    )
    .await;
    assert_eq!(st, 200);
    common::wait_for("claude cold resumed and holding turn", Duration::from_secs(10), || {
        ws.join("holding-turn.txt").exists() && read_u32(&ws.join("pid.txt")) != pid1
    })
    .await;
    let pid2 = read_u32(&ws.join("pid.txt"));
    unsafe { libc::kill(pid2 as libc::pid_t, libc::SIGKILL) };
    common::wait_for("leader received crash receipt on real SIGKILL", Duration::from_secs(12), || {
        let prompts = read_prompt_texts(&leader_dir);
        prompts.contains("error=\"process_exit\"") || prompts.contains("event=\"exit\"")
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
        &[
            ("PATH", &path_env),
            ("DROPPEN_AGENT_STATUS_POLL_MS", "100"),
            ("DROPPEN_RESIDENT_IDLE_MS", "1500"),
        ],
    )
    .await;

    // L7: GET /api/prefs reports `idleExitOverrideMs` when DROPPEN_RESIDENT_IDLE_MS is set.
    let (st, prefs) = http_json(server.addr, "GET", "/api/prefs", None, None).await;
    assert_eq!(st, 200);
    assert_eq!(prefs["idleExitOverrideMs"], 1500, "L7: env override must be surfaced on GET /api/prefs: {prefs}");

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

    // Wait for idle grace (1.5s): Codex app-server must exit cleanly!
    common::wait_for("codex idle exits", Duration::from_secs(12), || {
        !droppen_base::procs::alive(pid1)
    })
    .await;

    // Verify positive `turn_end` delivery AND ZERO `exit` status receipts + UI status idle.
    common::wait_for("leader received codex turn_end receipt", Duration::from_secs(10), || {
        read_prompt_texts(&leader_dir).contains("event=\"turn_end\"")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let leader_prompts = read_prompt_texts(&leader_dir);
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

    // M4 E2E: wait for Turn 3's Codex process to idle out, seed models_cache.json
    // where `gpt-5.4` does NOT support `xhigh`, store `effort: "xhigh"`, cold resume,
    // and assert `GET /api/sessions/codex/{id}` surfaces a visible notice in `notices`!
    let pid2 = read_u32(&ws.join("codex-pid.txt"));
    common::wait_for("codex pid2 idle exits", Duration::from_secs(12), || {
        !droppen_base::procs::alive(pid2)
    })
    .await;
    let codex_dir = home.path().join(".codex");
    std::fs::create_dir_all(&codex_dir).unwrap();
    std::fs::write(
        codex_dir.join("models_cache.json"),
        json!({
            "models": [{
                "slug": "gpt-5.4",
                "visibility": "list",
                "supported_reasoning_levels": [{"effort": "low"}, {"effort": "medium"}]
            }]
        })
        .to_string(),
    )
    .unwrap();
    let (st, _) = http_json(
        server.addr,
        "PUT",
        &format!("/api/composer-prefs/codex/{session_id}"),
        None,
        Some(&json!({ "model": "gpt-5.4", "effort": "xhigh" })),
    )
    .await;
    assert_eq!(st, 200);
    let (st, resp_body) = http_json(
        server.addr,
        "POST",
        "/api/agents/send",
        Some(&token),
        Some(&json!({
            "target": format!("codex/{session_id}"),
            "message": "codex cold resume stale effort notice",
        })),
    )
    .await;
    assert_eq!(st, 200, "codex turn 4 failed: {resp_body}");
    common::wait_for("codex turn 4 rpc logged", Duration::from_secs(10), || {
        std::fs::read_to_string(ws.join("codex-rpc.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains("\"turn/start\""))
            .count()
            >= 4
    })
    .await;
    let (st, codex_detail) = http_json(
        server.addr,
        "GET",
        &format!("/api/sessions/codex/{session_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert!(
        codex_detail["notices"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|n| n.as_str().is_some_and(|s| s.contains("xhigh")))),
        "M4: skipped Codex effort must surface in GET /api/sessions/codex/{{id}} notices: {codex_detail}"
    );
    // N6: stale `xhigh` effort was automatically cleared from stored picks on skip
    // (preserving `model` and `permission`), and saving a valid pick clears notices immediately.
    let (st, prefs_after_skip) = http_json(
        server.addr,
        "GET",
        &format!("/api/composer-prefs/codex/{session_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert!(
        prefs_after_skip["effort"].is_null(),
        "N6: skipped stale effort must be cleared from composer-prefs so it does not repeat: {prefs_after_skip}"
    );
    assert_eq!(prefs_after_skip["model"], "gpt-5.4", "N6: valid model must remain stored: {prefs_after_skip}");
    let (st, _) = http_json(
        server.addr,
        "PUT",
        &format!("/api/composer-prefs/codex/{session_id}"),
        None,
        Some(&json!({ "effort": "medium" })),
    )
    .await;
    assert_eq!(st, 200);
    let (st, detail_after_save) = http_json(
        server.addr,
        "GET",
        &format!("/api/sessions/codex/{session_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(
        detail_after_save["notices"],
        json!([]),
        "N6: valid composer-prefs save must clear session notices immediately: {detail_after_save}"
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
        &[
            ("PATH", &path_env),
            ("DROPPEN_AGENT_STATUS_POLL_MS", "100"),
            ("DROPPEN_RESIDENT_IDLE_MS", "1000"),
        ],
    )
    .await;

    // Register fake `agy`.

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

    // Positive `turn_end` delivery + ZERO `exit` receipts + UI status idle + cliChoice STILL says Turbo ON!
    common::wait_for("leader received acp turn_end receipt", Duration::from_secs(10), || {
        read_prompt_texts(&leader_dir).contains("event=\"turn_end\"")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let leader_prompts = read_prompt_texts(&leader_dir);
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

    // L2: invalid permission on PUT /api/composer-prefs/acp/{id} must return 400
    // and MUST NOT mutate the offline ACP transcript (cliChoice stays `turbo`).
    let (bad_st, _) = http_json(
        server.addr,
        "PUT",
        &format!("/api/composer-prefs/acp/{session_id}"),
        None,
        Some(&json!({ "permission": "--bad-flag" })),
    )
    .await;
    assert_eq!(bad_st, 400, "L2: invalid permission value must be rejected with 400");
    let (_, detail_after_bad) = http_json(
        server.addr,
        "GET",
        &format!("/api/sessions/acp/{session_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(
        detail_after_bad["cliChoice"]["permission"], "turbo",
        "L2: rejected PUT must not mutate offline ACP transcript: {detail_after_bad}"
    );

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

/// 4. Guardrail ① across Claude, Codex, and ACP: a dangerous mode entered by
///    the agent itself (NOT explicitly chosen by the user) — or sitting only
///    in source defaults — MUST NEVER be restored on cold resume. Covers:
///    - Claude: transcript carries `permissionMode: "bypassPermissions"` +
///      `defaults.claude.permission = "bypassPermissions"`
///    - Codex: rollout `turn_context` carries `danger-full-access` / `never`
///    - ACP: agent self-switches via `CurrentModeUpdate` + `ConfigOptionUpdate`
///      to both known `yolo` AND custom dangerous mode `allow-all` (persisted
///      into the ACP transcript via a warm follow-up turn before idle exit).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_server_agent_self_switched_dangerous_mode_never_restored_on_cold_resume() {
    let home = tempfile::tempdir().expect("tempdir");
    let _cleanup = CleanupGuard::new(home.path());
    let claude_ws = home.path().join("claude-self-ws");
    let codex_ws = home.path().join("codex-self-ws");
    let acp_yolo_ws = home.path().join("acp-self-yolo-ws");
    let acp_custom_ws = home.path().join("acp-self-custom-ws");
    for d in [&claude_ws, &codex_ws, &acp_yolo_ws, &acp_custom_ws] {
        std::fs::create_dir_all(d).unwrap();
    }

    let (path_env, fake_acp) = install_fake_bins(home.path());
    let server = common::spawn_server(
        home.path(),
        DEFAULT_INSTANCE,
        &[("PATH", &path_env), ("DROPPEN_RESIDENT_IDLE_MS", "1500")],
    )
    .await;

    // Seed source default for Claude to `bypassPermissions` to also verify defaults never leak into cold resume.
    let (st, _) = http_json(
        server.addr,
        "PUT",
        "/api/composer-prefs/claude",
        None,
        Some(&json!({ "permission": "bypassPermissions" })),
    )
    .await;
    assert_eq!(st, 200);

    // --- 4a. Claude: agent self-switches transcript to `bypassPermissions` ---
    let (st, claude_new) = http_json(
        server.addr,
        "POST",
        "/api/sessions/new",
        None,
        Some(&json!({
            "source": "claude",
            "cwd": claude_ws.to_string_lossy(),
            "text": "self-switch-bypass turn 1",
        })),
    )
    .await;
    assert_eq!(st, 200, "start claude: {claude_new}");
    let claude_id = claude_new["id"].as_str().expect("claude id").to_string();
    common::wait_for("claude pid 1", Duration::from_secs(10), || claude_ws.join("pid.txt").exists()).await;
    let claude_pid1 = read_u32(&claude_ws.join("pid.txt"));
    common::wait_for("claude idle exit", Duration::from_secs(12), || {
        !droppen_base::procs::alive(claude_pid1)
    })
    .await;

    // Confirm transcript actually recorded `bypassPermissions`, while stored pick has NO permission.
    let (_, claude_detail) = http_json(server.addr, "GET", &format!("/api/sessions/claude/{claude_id}"), None, None).await;
    assert_eq!(claude_detail["cliChoice"]["permission"], "bypassPermissions", "fixture must record self-switch: {claude_detail}");
    let (_, claude_stored) = http_json(server.addr, "GET", &format!("/api/composer-prefs/claude/{claude_id}"), None, None).await;
    assert!(claude_stored["permission"].is_null(), "no explicit user pick: {claude_stored}");

    // Cold-resume without explicit permission -> MUST NOT pass `--permission-mode bypassPermissions`!
    let (st, _) = http_json(
        server.addr,
        "POST",
        &format!("/api/sessions/claude/{claude_id}/message"),
        None,
        Some(&json!({ "text": "claude cold resume after self-switch" })),
    )
    .await;
    assert_eq!(st, 200);
    common::wait_for("claude cold spawn", Duration::from_secs(10), || {
        std::fs::read_to_string(claude_ws.join("argv.txt")).unwrap_or_default().lines().count() >= 2
    })
    .await;
    let claude_argvs: Vec<String> = std::fs::read_to_string(claude_ws.join("argv.txt"))
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert!(
        !claude_argvs[1].contains("bypassPermissions"),
        "Claude cold resume must NOT restore agent-self-switched or default bypassPermissions: {claude_argvs:?}"
    );
    let (_, claude_stored_after) = http_json(server.addr, "GET", &format!("/api/composer-prefs/claude/{claude_id}"), None, None).await;
    assert!(claude_stored_after["permission"].is_null(), "backfill must not store dangerous mode: {claude_stored_after}");

    // --- 4b. Codex: rollout `turn_context` self-switches to `danger-full-access` / `never` ---
    let (st, codex_new) = http_json(
        server.addr,
        "POST",
        "/api/sessions/new",
        None,
        Some(&json!({
            "source": "codex",
            "cwd": codex_ws.to_string_lossy(),
            "text": "self-switch-danger turn 1",
        })),
    )
    .await;
    assert_eq!(st, 200, "start codex: {codex_new}");
    let codex_id = codex_new["id"].as_str().expect("codex id").to_string();
    common::wait_for("codex pid 1", Duration::from_secs(10), || codex_ws.join("codex-pid.txt").exists()).await;
    let codex_pid1 = read_u32(&codex_ws.join("codex-pid.txt"));
    common::wait_for("codex idle exit", Duration::from_secs(12), || {
        !droppen_base::procs::alive(codex_pid1)
    })
    .await;

    let (_, codex_detail) = http_json(server.addr, "GET", &format!("/api/sessions/codex/{codex_id}"), None, None).await;
    assert_eq!(
        codex_detail["cliChoice"]["permission"], "full-access",
        "Codex rollout fixture must record self-switched dangerous mode: {codex_detail}"
    );
    let (_, codex_stored) = http_json(server.addr, "GET", &format!("/api/composer-prefs/codex/{codex_id}"), None, None).await;
    assert!(codex_stored["permission"].is_null(), "no explicit Codex pick: {codex_stored}");

    let (st, _) = http_json(
        server.addr,
        "POST",
        &format!("/api/sessions/codex/{codex_id}/message"),
        None,
        Some(&json!({ "text": "codex cold resume after self-switch" })),
    )
    .await;
    assert_eq!(st, 200);
    common::wait_for("codex cold turn 2", Duration::from_secs(10), || {
        std::fs::read_to_string(codex_ws.join("codex-rpc.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains("\"turn/start\""))
            .count()
            >= 2
    })
    .await;
    let codex_rpcs: Vec<Value> = std::fs::read_to_string(codex_ws.join("codex-rpc.jsonl"))
        .unwrap()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    let cold_turn = codex_rpcs.iter().rev().find(|r| r["method"] == "turn/start").expect("codex cold turn");
    assert_ne!(
        cold_turn["params"]["sandboxPolicy"]["type"], "dangerFullAccess",
        "Codex cold resume must NOT restore agent-self-switched dangerFullAccess: {cold_turn}"
    );
    let (_, codex_stored_after) = http_json(server.addr, "GET", &format!("/api/composer-prefs/codex/{codex_id}"), None, None).await;
    assert!(codex_stored_after["permission"].is_null());

    // --- 4c. ACP: agent self-switches to `yolo` AND custom dangerous mode `allow-all` ---
    let (st, _) = http_json(
        server.addr,
        "PUT",
        "/api/acp/agents/selfswitch",
        None,
        Some(&json!({
            "name": "SelfSwitchAgent",
            "command": fake_acp.to_string_lossy(),
            "args": ["--acp", "--stdio"],
            "env": "FAKE_AGENT_EXTRA_MODES=yolo,allow-all",
        })),
    )
    .await;
    assert_eq!(st, 200, "register selfswitch acp agent");

    // Warm turn 2 runs immediately (well within the 1.5s grace), causing driver
    // `record_choice()` to persist the agent-switched mode into the transcript before idle exit.

    for (mode, ws) in [("yolo", &acp_yolo_ws), ("allow-all", &acp_custom_ws)] {
        let (st, acp_new) = http_json(
            server.addr,
            "POST",
            "/api/sessions/new",
            None,
            Some(&json!({
                "source": "acp",
                "acpAgent": "selfswitch",
                "cwd": ws.to_string_lossy(),
                "text": format!("turn 1 self-switch-mode:{mode}"),
            })),
        )
        .await;
        assert_eq!(st, 200, "start acp ({mode}): {acp_new}");
        let acp_id = acp_new["id"].as_str().expect("acp id").to_string();
        common::wait_for("acp turn 1 done", Duration::from_secs(10), || {
            std::fs::read_to_string(ws.join("agent-calls.jsonl"))
                .unwrap_or_default()
                .lines()
                .filter(|l| l.contains("\"session/prompt\""))
                .count()
                >= 1
        })
        .await;

        // Warm turn 2: driver calls `record_choice()`, writing `Record::Config { permission: mode }` to transcript.
        let (st, _) = http_json(
            server.addr,
            "POST",
            &format!("/api/sessions/acp/{acp_id}/message"),
            None,
            Some(&json!({ "text": "warm turn 2" })),
        )
        .await;
        assert_eq!(st, 200);
        common::wait_for("acp transcript records self-switched mode", Duration::from_secs(10), || {
            let tfile = home
                .path()
                .join(".local/share/remote-hand/instances/default/acp-sessions/selfswitch")
                .join(format!("{acp_id}.jsonl"));
            std::fs::read_to_string(tfile)
                .unwrap_or_default()
                .contains(&format!("\"permission\":\"{mode}\""))
        })
        .await;

        // Wait for the ACP process to idle out cleanly after the 1.5s grace.
        common::wait_for("acp process idles out", Duration::from_secs(12), || {
            let res = tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(http_json(
                    server.addr,
                    "GET",
                    &format!("/api/sessions/acp/{acp_id}"),
                    None,
                    None,
                ))
            });
            res.1["summary"]["resident"].is_null()
        })
        .await;

        // Cold resume without explicit permission -> MUST NOT set `mode` to `yolo` or `allow-all`!
        let calls_before = std::fs::read_to_string(ws.join("agent-calls.jsonl"))
            .unwrap_or_default()
            .lines()
            .count();
        let (st, _) = http_json(
            server.addr,
            "POST",
            &format!("/api/sessions/acp/{acp_id}/message"),
            None,
            Some(&json!({ "text": "cold resume after agent self-switch" })),
        )
        .await;
        assert_eq!(st, 200);
        common::wait_for("acp cold prompt processed", Duration::from_secs(10), || {
            std::fs::read_to_string(ws.join("agent-calls.jsonl"))
                .unwrap_or_default()
                .lines()
                .filter(|l| l.contains("\"session/prompt\""))
                .count()
                >= 3
        })
        .await;

        let new_calls: Vec<Value> = std::fs::read_to_string(ws.join("agent-calls.jsonl"))
            .unwrap()
            .lines()
            .skip(calls_before)
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect();
        assert!(
            new_calls.iter().any(|c| c["method"] == "session/load"),
            "must have cold-resumed via session/load: {new_calls:?}"
        );
        assert!(
            !new_calls.iter().any(|c| {
                (c["method"] == "session/set_config_option" && c["params"]["value"] == mode)
                    || (c["method"] == "session/set_mode" && c["params"]["modeId"] == mode)
            }),
            "ACP cold resume must NOT restore agent-self-switched dangerous mode `{mode}`: {new_calls:?}"
        );
        let (_, acp_stored) = http_json(server.addr, "GET", &format!("/api/composer-prefs/acp/{acp_id}"), None, None).await;
        assert!(
            acp_stored["permission"].is_null(),
            "ACP self-switch `{mode}` must never be stored in composer_prefs: {acp_stored}"
        );
    }

    server.kill();
}

/// 5. Guardrails ②, ③, ④ across Claude (`bypassPermissions`), Codex
///    (`danger-full-access` / `bypass-all`), and ACP (`yolo`):
///    - Explicit user picks restore on cold resume;
///    - Manual turn-off stops restoring the dangerous mode and updates offline UI;
///    - Archiving clears stored permission across ALL 3 engines so unarchiving
///      never restores the dangerous mode;
///    - Guardrail ④: when an ACP agent stops offering `yolo`, cold resume skips
///      it and emits a user-visible system notice in the session transcript.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_server_dangerous_mode_guardrails_manual_off_archive_and_removed_mode_notice() {
    let home = tempfile::tempdir().expect("tempdir");
    let _cleanup = CleanupGuard::new(home.path());
    let probe = Probe::start_at(home.path()).await;
    let leader_dir = home.path().join("leader");
    let claude_ws = home.path().join("claude-guard-ws");
    let codex_ws = home.path().join("codex-guard-ws");
    let acp_ws = home.path().join("acp-guard-ws");
    for d in [&leader_dir, &claude_ws, &codex_ws, &acp_ws] {
        std::fs::create_dir_all(d).unwrap();
    }
    let managed = probe.managed_root();
    probe.seed_session(&managed, LEADER_ID, &leader_dir);
    let secret = probe.bus_secret().await;
    probe.stop().await;

    let (path_env, fake_acp) = install_fake_bins(home.path());
    let token = droppen_drive::agents::mint_token_with_secret(
        &secret,
        DEFAULT_INSTANCE,
        droppen_sessions::Source::Claude,
        LEADER_ID,
    );
    let server = common::spawn_server(
        home.path(),
        DEFAULT_INSTANCE,
        &[("PATH", &path_env), ("DROPPEN_RESIDENT_IDLE_MS", "1000")],
    )
    .await;

    // --- 5a. Claude: explicit `bypassPermissions` -> manual off -> archive clears ---
    let (st, claude_new) = http_json(
        server.addr,
        "POST",
        "/api/sessions/new",
        None,
        Some(&json!({
            "source": "claude",
            "cwd": claude_ws.to_string_lossy(),
            "permission": "bypassPermissions",
            "text": "claude bypass turn 1",
        })),
    )
    .await;
    assert_eq!(st, 200, "start claude bypass: {claude_new}");
    let claude_id = claude_new["id"].as_str().expect("claude id").to_string();
    common::wait_for("claude pid 1", Duration::from_secs(10), || claude_ws.join("pid.txt").exists()).await;
    let cpid1 = read_u32(&claude_ws.join("pid.txt"));
    common::wait_for("claude pid 1 exits", Duration::from_secs(12), || !droppen_base::procs::alive(cpid1)).await;

    // Cold resume restores `bypassPermissions`.
    let (st, _) = http_json(
        server.addr,
        "POST",
        &format!("/api/sessions/claude/{claude_id}/message"),
        None,
        Some(&json!({ "text": "claude cold turn 2" })),
    )
    .await;
    assert_eq!(st, 200);
    common::wait_for("claude spawn 2", Duration::from_secs(10), || {
        std::fs::read_to_string(claude_ws.join("argv.txt")).unwrap_or_default().lines().count() >= 2
    })
    .await;
    let cpid2 = read_u32(&claude_ws.join("pid.txt"));
    assert_ne!(cpid2, cpid1, "claude spawn 2 must publish its own pid before argv.txt");
    let claude_argvs: Vec<String> = std::fs::read_to_string(claude_ws.join("argv.txt")).unwrap().lines().map(str::to_owned).collect();
    assert!(claude_argvs[1].contains("bypassPermissions"), "explicit pick must restore: {claude_argvs:?}");
    common::wait_for("claude pid 2 exits", Duration::from_secs(12), || !droppen_base::procs::alive(cpid2)).await;

    // N7 (5a manual-off): switching Claude to `default` stops restoring `bypassPermissions`.
    assert_eq!(
        http_json(
            server.addr,
            "PUT",
            &format!("/api/composer-prefs/claude/{claude_id}"),
            None,
            Some(&json!({ "permission": "default" })),
        )
        .await
        .0,
        200
    );
    assert_eq!(
        http_json(
            server.addr,
            "POST",
            &format!("/api/sessions/claude/{claude_id}/message"),
            None,
            Some(&json!({ "text": "claude manual-off turn 3" })),
        )
        .await
        .0,
        200
    );
    common::wait_for("claude spawn 3 (manual-off)", Duration::from_secs(10), || {
        std::fs::read_to_string(claude_ws.join("argv.txt")).unwrap_or_default().lines().count() >= 3
    })
    .await;
    let cpid3_manual = read_u32(&claude_ws.join("pid.txt"));
    assert_ne!(cpid3_manual, cpid2, "claude spawn 3 must publish its own pid before argv.txt");
    let claude_argvs: Vec<String> = std::fs::read_to_string(claude_ws.join("argv.txt")).unwrap().lines().map(str::to_owned).collect();
    assert!(
        !claude_argvs[2].contains("bypassPermissions"),
        "N7: manual-off Claude cold resume must NOT restore bypassPermissions: {claude_argvs:?}"
    );
    common::wait_for("claude pid 3 exits", Duration::from_secs(12), || !droppen_base::procs::alive(cpid3_manual)).await;

    // Re-pick `bypassPermissions`, then archive -> unarchive -> stored permission is cleared and cold resume does NOT pass `bypassPermissions`!
    assert_eq!(
        http_json(
            server.addr,
            "PUT",
            &format!("/api/composer-prefs/claude/{claude_id}"),
            None,
            Some(&json!({ "permission": "bypassPermissions" })),
        )
        .await
        .0,
        200
    );
    let (arch_st, arch_body) = http_json(server.addr, "POST", &format!("/api/sessions/claude/{claude_id}/archive"), None, None).await;
    assert_eq!(arch_st, 200, "archive claude: {arch_body}");
    let (_, claude_after_arch) = http_json(server.addr, "GET", &format!("/api/composer-prefs/claude/{claude_id}"), None, None).await;
    assert!(claude_after_arch["permission"].is_null(), "archiving Claude must clear stored permission: {claude_after_arch}");
    let (st, unarch) = http_json(
        server.addr,
        "POST",
        "/api/agents/sessions/unarchive",
        Some(&token),
        Some(&json!({ "target": format!("claude/{claude_id}") })),
    )
    .await;
    assert_eq!(st, 200, "unarchive claude: {unarch}");
    assert_eq!(
        http_json(
            server.addr,
            "POST",
            &format!("/api/sessions/claude/{claude_id}/message"),
            None,
            Some(&json!({ "text": "claude post-archive turn 4" })),
        )
        .await
        .0,
        200
    );
    common::wait_for("claude spawn 4 (post-archive)", Duration::from_secs(10), || {
        std::fs::read_to_string(claude_ws.join("argv.txt")).unwrap_or_default().lines().count() >= 4
    })
    .await;
    let claude_argvs: Vec<String> = std::fs::read_to_string(claude_ws.join("argv.txt")).unwrap().lines().map(str::to_owned).collect();
    assert!(
        !claude_argvs[3].contains("bypassPermissions"),
        "post-archive Claude cold resume must NOT restore bypassPermissions: {claude_argvs:?}"
    );

    // --- 5b. Codex: explicit `danger-full-access` & `bypass-all` -> manual off -> archive clears ---
    let (st, codex_new) = http_json(
        server.addr,
        "POST",
        "/api/sessions/new",
        None,
        Some(&json!({
            "source": "codex",
            "cwd": codex_ws.to_string_lossy(),
            "permission": "danger-full-access",
            "text": "codex danger turn 1",
        })),
    )
    .await;
    assert_eq!(st, 200, "start codex danger: {codex_new}");
    let codex_id = codex_new["id"].as_str().expect("codex id").to_string();
    common::wait_for("codex pid 1", Duration::from_secs(10), || codex_ws.join("codex-pid.txt").exists()).await;
    let xpid1 = read_u32(&codex_ws.join("codex-pid.txt"));
    common::wait_for("codex pid 1 exits", Duration::from_secs(12), || !droppen_base::procs::alive(xpid1)).await;

    // Manual turn-off to `auto` -> cold resume uses `workspaceWrite`!
    assert_eq!(
        http_json(
            server.addr,
            "PUT",
            &format!("/api/composer-prefs/codex/{codex_id}"),
            None,
            Some(&json!({ "permission": "auto" })),
        )
        .await
        .0,
        200
    );
    assert_eq!(
        http_json(
            server.addr,
            "POST",
            &format!("/api/sessions/codex/{codex_id}/message"),
            None,
            Some(&json!({ "text": "codex manual-off turn 2" })),
        )
        .await
        .0,
        200
    );
    common::wait_for("codex turn 2", Duration::from_secs(10), || {
        std::fs::read_to_string(codex_ws.join("codex-rpc.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains("\"turn/start\""))
            .count()
            >= 2
    })
    .await;
    let rpcs: Vec<Value> = std::fs::read_to_string(codex_ws.join("codex-rpc.jsonl")).unwrap().lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let turn2 = rpcs.iter().rev().find(|r| r["method"] == "turn/start").unwrap();
    assert_eq!(turn2["params"]["sandboxPolicy"]["type"], "workspaceWrite", "manual off must take effect: {turn2}");
    let xpid2 = read_u32(&codex_ws.join("codex-pid.txt"));
    common::wait_for("codex pid 2 exits and resident clears", Duration::from_secs(12), || {
        if droppen_base::procs::alive(xpid2) {
            return false;
        }
        let res = tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(http_json(
                server.addr,
                "GET",
                &format!("/api/sessions/codex/{codex_id}"),
                None,
                None,
            ))
        });
        res.1["summary"]["resident"].is_null()
    })
    .await;

    // Switch to `bypass-all` -> archive -> unarchive -> stored permission cleared & cold resume is NOT `dangerFullAccess`!
    assert_eq!(
        http_json(
            server.addr,
            "PUT",
            &format!("/api/composer-prefs/codex/{codex_id}"),
            None,
            Some(&json!({ "permission": "bypass-all" })),
        )
        .await
        .0,
        200
    );
    let (arch_st, arch_body) = http_json(server.addr, "POST", &format!("/api/sessions/codex/{codex_id}/archive"), None, None).await;
    assert_eq!(arch_st, 200, "archive codex: {arch_body}");
    let (_, codex_after_arch) = http_json(server.addr, "GET", &format!("/api/composer-prefs/codex/{codex_id}"), None, None).await;
    assert!(codex_after_arch["permission"].is_null(), "archiving Codex must clear stored permission: {codex_after_arch}");
    let (st, unarch) = http_json(
        server.addr,
        "POST",
        "/api/agents/sessions/unarchive",
        Some(&token),
        Some(&json!({ "target": format!("codex/{codex_id}") })),
    )
    .await;
    assert_eq!(st, 200, "unarchive codex: {unarch}");
    assert_eq!(
        http_json(
            server.addr,
            "POST",
            &format!("/api/sessions/codex/{codex_id}/message"),
            None,
            Some(&json!({ "text": "codex post-archive turn 3" })),
        )
        .await
        .0,
        200
    );
    common::wait_for("codex turn 3", Duration::from_secs(10), || {
        std::fs::read_to_string(codex_ws.join("codex-rpc.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains("\"turn/start\""))
            .count()
            >= 3
    })
    .await;
    let rpcs: Vec<Value> = std::fs::read_to_string(codex_ws.join("codex-rpc.jsonl")).unwrap().lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let turn3 = rpcs.iter().rev().find(|r| r["method"] == "turn/start").unwrap();
    assert_ne!(
        turn3["params"]["sandboxPolicy"]["type"], "dangerFullAccess",
        "post-archive Codex cold resume must NOT restore bypass-all: {turn3}"
    );

    // --- 5c. ACP `yolo`: restore -> offline UI parity -> manual off -> archive -> removed mode notice ---
    assert_eq!(
        http_json(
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
        .await
        .0,
        200
    );

    let (st, acp_new) = http_json(
        server.addr,
        "POST",
        "/api/sessions/new",
        None,
        Some(&json!({
            "source": "acp",
            "acpAgent": "yoloagent",
            "cwd": acp_ws.to_string_lossy(),
            "permission": "yolo",
            "text": "acp yolo turn 1",
        })),
    )
    .await;
    assert_eq!(st, 200, "start acp yolo: {acp_new}");
    let acp_id = acp_new["id"].as_str().expect("acp id").to_string();
    common::wait_for("acp yolo idle exit 1", Duration::from_secs(12), || {
        let res = tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(http_json(
                server.addr,
                "GET",
                &format!("/api/sessions/acp/{acp_id}"),
                None,
                None,
            ))
        });
        res.1["summary"]["resident"].is_null() && res.1["cliChoice"]["permission"] == "yolo"
    })
    .await;

    // Cold resume restores `yolo`.
    let calls_before = std::fs::read_to_string(acp_ws.join("agent-calls.jsonl")).unwrap_or_default().lines().count();
    assert_eq!(
        http_json(
            server.addr,
            "POST",
            &format!("/api/sessions/acp/{acp_id}/message"),
            None,
            Some(&json!({ "text": "acp yolo cold turn 2" })),
        )
        .await
        .0,
        200
    );
    common::wait_for("acp yolo turn 2 done", Duration::from_secs(10), || {
        std::fs::read_to_string(acp_ws.join("agent-calls.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains("\"session/prompt\""))
            .count()
            >= 2
    })
    .await;
    let turn2_calls: Vec<Value> = std::fs::read_to_string(acp_ws.join("agent-calls.jsonl"))
        .unwrap()
        .lines()
        .skip(calls_before)
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    assert!(
        turn2_calls.iter().any(|c| c["method"] == "session/set_config_option" && c["params"]["value"] == "yolo"),
        "explicit yolo must be restored on cold resume: {turn2_calls:?}"
    );
    common::wait_for("acp yolo idle exit 2", Duration::from_secs(12), || {
        let res = tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(http_json(
                server.addr,
                "GET",
                &format!("/api/sessions/acp/{acp_id}"),
                None,
                None,
            ))
        });
        res.1["summary"]["resident"].is_null()
    })
    .await;

    // Offline manual turn-off updates BOTH composer-prefs AND transcript `cliChoice` immediately (Guardrail ② + ③)!
    assert_eq!(
        http_json(
            server.addr,
            "PUT",
            &format!("/api/composer-prefs/acp/{acp_id}"),
            None,
            Some(&json!({ "permission": "default" })),
        )
        .await
        .0,
        200
    );
    common::wait_for("acp offline cliChoice updated to default", Duration::from_secs(5), || {
        let res = tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(http_json(
                server.addr,
                "GET",
                &format!("/api/sessions/acp/{acp_id}"),
                None,
                None,
            ))
        });
        res.1["cliChoice"]["permission"] == "default"
    })
    .await;

    // N7 (5c archive -> unarchive): pick `yolo`, archive, unarchive -> stored `yolo` is cleared and cold resume does NOT restore `yolo`!
    assert_eq!(
        http_json(
            server.addr,
            "PUT",
            &format!("/api/composer-prefs/acp/{acp_id}"),
            None,
            Some(&json!({ "permission": "yolo" })),
        )
        .await
        .0,
        200
    );
    let (arch_st, arch_body) = http_json(server.addr, "POST", &format!("/api/sessions/acp/{acp_id}/archive"), None, None).await;
    assert_eq!(arch_st, 200, "N7: archive acp yolo: {arch_body}");
    let (_, acp_after_arch) = http_json(server.addr, "GET", &format!("/api/composer-prefs/acp/{acp_id}"), None, None).await;
    assert!(acp_after_arch["permission"].is_null(), "N7: archiving ACP must clear stored yolo: {acp_after_arch}");
    let (st, unarch) = http_json(
        server.addr,
        "POST",
        "/api/agents/sessions/unarchive",
        Some(&token),
        Some(&json!({ "target": format!("acp/{acp_id}") })),
    )
    .await;
    assert_eq!(st, 200, "N7: unarchive acp: {unarch}");
    let calls_before_unarch = std::fs::read_to_string(acp_ws.join("agent-calls.jsonl")).unwrap_or_default().lines().count();
    assert_eq!(
        http_json(
            server.addr,
            "POST",
            &format!("/api/sessions/acp/{acp_id}/message"),
            None,
            Some(&json!({ "text": "acp post-archive turn 3" })),
        )
        .await
        .0,
        200
    );
    common::wait_for("acp post-archive turn 3 done", Duration::from_secs(10), || {
        std::fs::read_to_string(acp_ws.join("agent-calls.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains("\"session/prompt\""))
            .count()
            >= 3
    })
    .await;
    let post_unarch_calls: Vec<Value> = std::fs::read_to_string(acp_ws.join("agent-calls.jsonl"))
        .unwrap()
        .lines()
        .skip(calls_before_unarch)
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    assert!(
        !post_unarch_calls.iter().any(|c| c["params"]["value"] == "yolo" || c["params"]["modeId"] == "yolo"),
        "N7: post-archive ACP cold resume must NOT restore yolo: {post_unarch_calls:?}"
    );
    common::wait_for("acp post-archive idle exit", Duration::from_secs(12), || {
        let res = tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(http_json(
                server.addr,
                "GET",
                &format!("/api/sessions/acp/{acp_id}"),
                None,
                None,
            ))
        });
        res.1["summary"]["resident"].is_null()
    })
    .await;

    // Guardrail ④ + N6: pick `yolo` again, then reconfigure agent so it NO LONGER offers `yolo`.
    // Cold resume must skip `yolo`, emit a visible system notice, AND clear stale `yolo` from composer-prefs!
    assert_eq!(
        http_json(
            server.addr,
            "PUT",
            &format!("/api/composer-prefs/acp/{acp_id}"),
            None,
            Some(&json!({ "permission": "yolo" })),
        )
        .await
        .0,
        200
    );
    assert_eq!(
        http_json(
            server.addr,
            "PUT",
            "/api/acp/agents/yoloagent",
            None,
            Some(&json!({
                "name": "YoloAgent",
                "command": fake_acp.to_string_lossy(),
                "args": ["--acp", "--stdio"],
                "env": "",
            })),
        )
        .await
        .0,
        200
    );
    let calls_before = std::fs::read_to_string(acp_ws.join("agent-calls.jsonl")).unwrap_or_default().lines().count();
    assert_eq!(
        http_json(
            server.addr,
            "POST",
            &format!("/api/sessions/acp/{acp_id}/message"),
            None,
            Some(&json!({ "text": "acp cold turn 4 after yolo removed" })),
        )
        .await
        .0,
        200
    );
    common::wait_for("acp turn 4 done", Duration::from_secs(10), || {
        std::fs::read_to_string(acp_ws.join("agent-calls.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains("\"session/prompt\""))
            .count()
            >= 4
    })
    .await;
    let turn4_calls: Vec<Value> = std::fs::read_to_string(acp_ws.join("agent-calls.jsonl"))
        .unwrap()
        .lines()
        .skip(calls_before)
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    assert!(
        !turn4_calls.iter().any(|c| c["params"]["value"] == "yolo" || c["params"]["modeId"] == "yolo"),
        "removed yolo must be skipped on cold resume: {turn4_calls:?}"
    );
    let (_, detail_after_skip) = http_json(
        server.addr,
        "GET",
        &format!("/api/sessions/acp/{acp_id}"),
        None,
        None,
    )
    .await;
    assert!(
        detail_after_skip["items"]
            .as_array()
            .expect("items")
            .iter()
            .any(|i| i["role"] == "system" && i["text"].as_str().is_some_and(|t| t.contains("yolo"))),
        "Guardrail ④: skipped removed `yolo` mode must surface as a visible system notice: {}",
        detail_after_skip["items"]
    );
    let (_, acp_prefs_after_skip) = http_json(
        server.addr,
        "GET",
        &format!("/api/composer-prefs/acp/{acp_id}"),
        None,
        None,
    )
    .await;
    assert!(
        acp_prefs_after_skip["permission"].is_null(),
        "N6: skipped stale ACP yolo must be cleared from composer-prefs so it does not repeat: {acp_prefs_after_skip}"
    );

    // --- 5d. M5: Archiving preserves SAFE permissions (`plan` on Claude, `read-only` on Codex) ---
    let (st, _) = http_json(
        server.addr,
        "PUT",
        &format!("/api/composer-prefs/claude/{claude_id}"),
        None,
        Some(&json!({ "permission": "plan" })),
    )
    .await;
    assert_eq!(st, 200);
    let cpid3 = read_u32(&claude_ws.join("pid.txt"));
    common::wait_for("claude pid 3 exits", Duration::from_secs(12), || !droppen_base::procs::alive(cpid3)).await;
    let (arch_st, arch_body) = http_json(server.addr, "POST", &format!("/api/sessions/claude/{claude_id}/archive"), None, None).await;
    assert_eq!(arch_st, 200, "archive claude: {arch_body}");
    let (_, claude_safe_arch) = http_json(server.addr, "GET", &format!("/api/composer-prefs/claude/{claude_id}"), None, None).await;
    assert_eq!(
        claude_safe_arch["permission"], "plan",
        "M5: archiving Claude must preserve safe `plan` permission: {claude_safe_arch}"
    );

    let (st, _) = http_json(
        server.addr,
        "PUT",
        &format!("/api/composer-prefs/codex/{codex_id}"),
        None,
        Some(&json!({ "permission": "read-only" })),
    )
    .await;
    assert_eq!(st, 200);
    let xpid3 = read_u32(&codex_ws.join("codex-pid.txt"));
    common::wait_for("codex pid 3 exits", Duration::from_secs(12), || !droppen_base::procs::alive(xpid3)).await;
    assert_eq!(http_json(server.addr, "POST", &format!("/api/sessions/codex/{codex_id}/archive"), None, None).await.0, 200);
    let (_, codex_safe_arch) = http_json(server.addr, "GET", &format!("/api/composer-prefs/codex/{codex_id}"), None, None).await;
    assert_eq!(
        codex_safe_arch["permission"], "read-only",
        "M5: archiving Codex must preserve safe `read-only` permission: {codex_safe_arch}"
    );

    // --- 5e. M1 (Claude): two concurrent sends during the idle-exit window BOTH deliver ---
    let race_ws = home.path().join("claude-race-ws");
    std::fs::create_dir_all(&race_ws).unwrap();
    std::fs::write(race_ws.join("exit-hold"), "").unwrap();
    let (st, race_new) = http_json(
        server.addr,
        "POST",
        "/api/sessions/new",
        None,
        Some(&json!({
            "source": "claude",
            "cwd": race_ws.to_string_lossy(),
            "text": "race initial",
        })),
    )
    .await;
    assert_eq!(st, 200, "start race claude: {race_new}");
    let race_id = race_new["id"].as_str().expect("race id").to_string();
    common::wait_for("claude entered exit-hold window", Duration::from_secs(10), || {
        race_ws.join("exit-holding.txt").exists()
    })
    .await;
    let addr = server.addr;
    let tok1 = token.clone();
    let tok2 = token.clone();
    let target = format!("claude/{race_id}");
    let t1 = target.clone();
    let t2 = target.clone();
    let f1 = tokio::spawn(async move {
        http_json(
            addr,
            "POST",
            "/api/agents/send",
            Some(&tok1),
            Some(&json!({ "target": t1, "message": "claude-race-msg-1" })),
        )
        .await
    });
    let f2 = tokio::spawn(async move {
        http_json(
            addr,
            "POST",
            "/api/agents/send",
            Some(&tok2),
            Some(&json!({ "target": t2, "message": "claude-race-msg-2" })),
        )
        .await
    });
    let (r1, r2) = tokio::join!(f1, f2);
    let (st1, b1) = r1.expect("join f1");
    let (st2, b2) = r2.expect("join f2");
    assert_eq!(st1, 200, "M1: concurrent Claude send 1 must succeed: {b1}");
    assert_eq!(st2, 200, "M1: concurrent Claude send 2 must succeed: {b2}");
    common::wait_for("both concurrent Claude prompts delivered", Duration::from_secs(10), || {
        let log = std::fs::read_to_string(race_ws.join("prompts.txt")).unwrap_or_default();
        log.contains("claude-race-msg-1") && log.contains("claude-race-msg-2")
    })
    .await;

    server.kill();
}
