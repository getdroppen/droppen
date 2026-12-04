//! Claude Code exit-after-turn graceful retirement, end to end:
//! real standalone `droppen-server` binary + real `session-shim` + fake `claude`
//! CLI across idle retirement, warm reuse, cold `--resume`, exception guards
//! (background tasks, `CronCreate`, non-MCP child processes), archive/unarchive,
//! boot adoption of archived sessions, status receipts, UI status, and
//! send-vs-retire races.

use crate::support;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use droppen_instance::instance::DEFAULT_INSTANCE;
use serde_json::{json, Value};
use support::{common, prompts, release_turn, wait_for_prompts, Probe};

const LEADER_ID: &str = "dddddddd-1111-4111-8111-dddddddddddd";

/// Custom single-process Python 3 fake `claude` binary used only by the real
/// `droppen-server` processes spawned inside these tests (prepended to `PATH`
/// per server).
///
/// Running background-task notifications (`emit_monitor`, `emit_bg_bash`,
/// `emit_bg_agent`, `emit_bg_and_wakeup`) inside the same process via `select()`
/// guarantees ZERO child subshells — eliminating L11 child-process confounding
/// so the task-tracker guards are tested purely on their own.
const RETIRE_FAKE_CLAUDE: &str = r#"#!/usr/bin/env python3
import json
import os
import select
import signal
import subprocess
import sys
import time

cwd = os.getcwd()
root = cwd
while root != "/" and not os.path.exists(os.path.join(root, ".rh-test-root")):
    root = os.path.dirname(root)
if not os.path.exists(os.path.join(root, ".rh-test-root")):
    sys.exit(97)

def p(name):
    return os.path.join(cwd, name)

# The test polls for `child_pid.txt` and parses it the moment it appears, so it
# is written whole under another name first: opened in place, it would exist
# empty until the pid was written.
def write_child_pid(pid):
    with open(p("child_pid.tmp"), "w", encoding="utf-8") as fp:
        fp.write(f"{pid}\n")
    os.replace(p("child_pid.tmp"), p("child_pid.txt"))

if os.path.exists(p("ignore_sigterm")):
    signal.signal(signal.SIGTERM, signal.SIG_IGN)

for f in ("spawn.done",):
    try:
        os.remove(p(f))
    except FileNotFoundError:
        pass

with open(p("argv.tmp"), "wb") as fp:
    for arg in sys.argv[1:]:
        fp.write(arg.encode("utf-8") + b"\0")
with open(p("env.tmp"), "w", encoding="utf-8") as fp:
    for k, v in os.environ.items():
        fp.write(f"{k}={v}\n")
os.replace(p("argv.tmp"), p("argv.bin"))
os.replace(p("env.tmp"), p("env.txt"))
with open(p("pid.tmp"), "w", encoding="utf-8") as fp:
    fp.write(f"{os.getpid()}\n")
os.replace(p("pid.tmp"), p("pid.txt"))
with open(p("calls.txt"), "a", encoding="utf-8") as fp:
    fp.write("call\n")
open(p("spawn.done"), "w").close()

session = ""
prev = ""
for arg in sys.argv[1:]:
    if prev in ("--resume", "--session-id"):
        session = arg
    prev = arg

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

emit({"type": "system", "subtype": "hook_started"})
emit({"type": "system", "subtype": "init", "session_id": session, "model": "claude-sonnet-4-6"})

active_bg_triggers = []  # list of (trigger_file, task_id, spontaneous_turn_after)
spawned_children = []
buf = b""
stdin_fd = sys.stdin.fileno()
stdin_open = True

def process_line(line):
    with open(p("stdin.jsonl"), "a", encoding="utf-8") as fp:
        fp.write(line + "\n")
    if "control_request" in line:
        emit({"type": "control_response", "response": {"subtype": "success"}})
        return
    if os.path.exists(p("hold")):
        n = 0
        while not os.path.exists(p("go")):
            if not os.path.isdir(cwd) or os.getppid() == 1 or n >= 6000:
                sys.exit(97)
            time.sleep(0.02)
            n += 1
        try:
            os.remove(p("go"))
        except FileNotFoundError:
            pass
    if os.path.exists(p("exit.txt")):
        code = int(open(p("exit.txt")).read().strip() or "1")
        os.remove(p("exit.txt"))
        sys.exit(code)
    if os.path.exists(p("emit_question")):
        os.remove(p("emit_question"))
        emit({
            "type": "control_request",
            "request_id": "req-e2e-q",
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "AskUserQuestion",
                "tool_use_id": "tu-e2e-q",
                "input": {
                    "questions": [{
                        "question": "continue?",
                        "header": "Q",
                        "options": [{"label": "Yes", "description": "go"}],
                        "multiSelect": False,
                    }]
                },
            },
        })
        while True:
            r, _, _ = select.select([stdin_fd], [], [], 0.05)
            if r:
                chunk = os.read(stdin_fd, 4096)
                if not chunk:
                    sys.exit(0)
                with open(p("stdin.jsonl"), "ab") as fp:
                    fp.write(chunk)
            if not os.path.isdir(cwd):
                sys.exit(0)
    if os.path.exists(p("emit_monitor")):
        os.remove(p("emit_monitor"))
        emit({"type": "system", "subtype": "task_started", "task_id": "mon-e2e", "task_type": "monitor", "description": "watch build"})
        active_bg_triggers.append(("finish_monitor", "mon-e2e", False))
    if os.path.exists(p("emit_bg_bash")):
        os.remove(p("emit_bg_bash"))
        emit({"type": "system", "subtype": "task_started", "task_id": "bash-e2e", "task_type": "local_bash", "description": "cargo test"})
        active_bg_triggers.append(("finish_bg_bash", "bash-e2e", False))
    if os.path.exists(p("emit_bg_agent")):
        os.remove(p("emit_bg_agent"))
        emit({"type": "system", "subtype": "task_started", "task_id": "agent-e2e", "task_type": "local_agent", "description": "research subagent"})
        active_bg_triggers.append(("finish_bg_agent", "agent-e2e", False))
    if os.path.exists(p("emit_bg_and_wakeup")):
        os.remove(p("emit_bg_and_wakeup"))
        emit({"type": "system", "subtype": "task_started", "task_id": "bg-wk-e2e", "task_type": "local_bash", "description": "bg tests"})
        emit({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "tool_use", "id": "tu-wk-bg", "name": "ScheduleWakeup", "input": {"delaySeconds": 60}}]}})
        emit({"type": "user", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "tu-wk-bg", "content": "scheduled"}]}})
        active_bg_triggers.append(("finish_bg_wk", "bg-wk-e2e", True))
    if os.path.exists(p("emit_wakeup")):
        os.remove(p("emit_wakeup"))
        emit({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "tool_use", "id": "tu-wk-loop", "name": "ScheduleWakeup", "input": {"delaySeconds": 60}}]}})
        emit({"type": "user", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "tu-wk-loop", "content": "scheduled"}]}})
    if os.path.exists(p("emit_cron_create")):
        os.remove(p("emit_cron_create"))
        emit({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "tool_use", "id": "tu-cc", "name": "CronCreate", "input": {"cron": "*/5 * * * *", "prompt": "ping", "recurring": True}}]}})
        emit({"type": "user", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "tu-cc", "content": "{\"id\":\"cron-e2e-1\"}"}]}})
    if os.path.exists(p("emit_cron_delete")):
        os.remove(p("emit_cron_delete"))
        emit({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "tool_use", "id": "tu-cd", "name": "CronDelete", "input": {"id": "cron-e2e-1"}}]}})
        emit({"type": "user", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "tu-cd", "content": "deleted"}]}})
    if os.path.exists(p("emit_child")):
        os.remove(p("emit_child"))
        proc = subprocess.Popen(["sleep", "60"])
        spawned_children.append(proc)
        write_child_pid(proc.pid)
    if os.path.exists(p("emit_secret_child")):
        os.remove(p("emit_secret_child"))
        proc = subprocess.Popen([
            "/bin/sh",
            "-c",
            "sleep 60",
            "secret-worker",
            "Authorization: Bearer ghp_e2e_secret_token",
            "postgres://alice:hunter2@db.local/app",
        ])
        spawned_children.append(proc)
        write_child_pid(proc.pid)
    # T2: emit an `assistant` speech line on every normal turn so restart replay
    # sees a real Speech event (proving H2 does not clear ScheduleWakeup on it).
    emit({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "text", "text": "ok"}]}})
    emit({"type": "result", "subtype": "success", "is_error": False, "result": "ok"})

while stdin_open:
    # Check single-process background task completion triggers without any child subshells.
    remaining = []
    for trig, task_id, spontaneous in active_bg_triggers:
        if os.path.exists(p(trig)):
            emit({"type": "system", "subtype": "task_notification", "task_id": task_id, "status": "completed"})
            if spontaneous:
                emit({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "text", "text": "background finished"}]}})
                emit({"type": "result", "subtype": "success", "is_error": False, "result": "background finished"})
                open(p("spontaneous_done"), "w").close()
        else:
            remaining.append((trig, task_id, spontaneous))
    active_bg_triggers = remaining

    r, _, _ = select.select([stdin_fd], [], [], 0.02)
    if r:
        chunk = os.read(stdin_fd, 4096)
        if not chunk:
            stdin_open = False
            break
        buf += chunk
        while b"\n" in buf:
            raw_line, buf = buf.split(b"\n", 1)
            process_line(raw_line.decode("utf-8", errors="replace"))
    if not os.path.isdir(cwd):
        sys.exit(0)

if os.path.exists(p("ignore_sigterm")):
    open(p("eof_seen"), "w").close()
    # Stay alive ignoring stdin EOF and SIGTERM until test tempdir cleanup kills us.
    for _ in range(1500):
        if not os.path.isdir(cwd):
            break
        time.sleep(0.05)
    sys.exit(0)

if os.path.exists(p("eof_delay.txt")):
    # Read before `eof_seen` appears: the test may remove the file as soon as
    # it sees that. `eof_slept` then marks the delay as served in full.
    delay = float(open(p("eof_delay.txt")).read().strip() or "0")
    open(p("eof_seen"), "w").close()
    time.sleep(delay)
    open(p("eof_slept"), "w").close()
sys.exit(0)
"#;

/// RAII cleanup guard that kills any leftover fake claude / shim process groups
/// recorded in the instance's `runs.json` when a test finishes or panics (L11).
struct ResidentCleanupGuard {
    paths: droppen_instance::paths::Paths,
}

impl ResidentCleanupGuard {
    fn new(home: &Path) -> Self {
        Self {
            paths: droppen_instance::paths::Paths::for_instance(home.to_path_buf(), DEFAULT_INSTANCE),
        }
    }
}

impl Drop for ResidentCleanupGuard {
    fn drop(&mut self) {
        let runs_path = self.paths.instance_dir().join("runs.json");
        if let Ok(raw) = std::fs::read_to_string(&runs_path) {
            if let Ok(Value::Array(records)) = serde_json::from_str::<Value>(&raw) {
                for rec in records {
                    let cli_pid = rec.get("cliPid").and_then(Value::as_u64).unwrap_or(0) as u32;
                    let shim_pid = rec.get("pid").and_then(Value::as_u64).unwrap_or(0) as u32;
                    // SAFETY: sending SIGKILL to our test's own shim/claude process groups on test exit.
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

fn install_custom_claude(home: &Path) -> String {
    let bin = home.join("custom-bin");
    std::fs::create_dir_all(&bin).expect("custom bin dir");
    let claude = bin.join("claude");
    std::fs::write(&claude, RETIRE_FAKE_CLAUDE).expect("write custom claude");
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).expect("chmod claude");
    let current = std::env::var("PATH").unwrap_or_default();
    format!("{}:{current}", bin.display())
}

fn read_pid(dir: &Path) -> u32 {
    std::fs::read_to_string(dir.join("pid.txt"))
        .expect("pid.txt")
        .trim()
        .parse()
        .expect("numeric pid")
}

fn make_dir(home: &Path, name: &str) -> PathBuf {
    let dir = home.join(name);
    std::fs::create_dir_all(&dir).expect("workspace dir");
    dir
}

async fn kill_server_and_wait(server: &common::Spawned) {
    server.kill();
    common::wait_for("server process to exit and release instance lock", Duration::from_secs(10), || {
        !droppen_base::procs::alive(server.pid)
    })
    .await;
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

async fn http_get_json(addr: std::net::SocketAddr, path: &str, token: Option<&str>) -> (u16, Value) {
    let (status, raw) = http_request(addr, "GET", path, token, None).await;
    let json = serde_json::from_str(&raw).unwrap_or_else(|e| panic!("bad json ({status}): {e}: {raw}"));
    (status, json)
}

async fn http_post_json(addr: std::net::SocketAddr, path: &str, token: Option<&str>, body: &Value) -> (u16, Value) {
    let encoded = body.to_string();
    let (status, raw) = http_request(addr, "POST", path, token, Some(&encoded)).await;
    let json = serde_json::from_str(&raw).unwrap_or_else(|e| panic!("bad json ({status}): {e}: {raw}"));
    (status, json)
}

/// 1. End-to-end exit-after-turn lifecycle on real `droppen-server` + real
///    `session-shim`:
///    - Message arriving within the grace period reuses the warm resident (same PID).
///    - After the grace period elapses, the resident retires cleanly via stdin EOF.
///    - Idle retirement emits ZERO `exit` status receipts to `reportTo` and keeps
///      UI status (`summary.status` = `"waiting"`, agent `activity` = `"idle"`)
///      identical to idle before exit.
///    - A subsequent message cold-`--resume`s a new process preserving `model`,
///      `effort`, and `permission`.
///    - A real mid-turn crash still emits an error/exit status receipt.
#[tokio::test]
async fn real_server_idle_exit_warm_reuse_cold_resume_status_and_ui() {
    let home = tempfile::tempdir().expect("tempdir");
    let _cleanup = ResidentCleanupGuard::new(home.path());
    let probe = Probe::start_at(home.path()).await;
    let leader_dir = make_dir(home.path(), "leader");
    let worker_ws = make_dir(home.path(), "worker-ws");
    let managed = probe.managed_root();
    probe.seed_session(&managed, LEADER_ID, &leader_dir);
    let secret = probe.bus_secret().await;
    probe.stop().await;

    let path_env = install_custom_claude(home.path());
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
            ("DROPPEN_RESIDENT_IDLE_MS", "4000"),
            ("DROPPEN_AGENT_STATUS_POLL_MS", "100"),
        ],
    )
    .await;

    // Start worker via agent bus (reportTo defaults to LEADER_ID).
    let (status, started) = http_post_json(
        server.addr,
        "/api/agents/sessions",
        Some(&token),
        &json!({
            "cwd": worker_ws.to_string_lossy(),
            "initialPrompt": "turn one",
            "model": "claude-sonnet-4-6",
            "effort": "high",
            "permission": "acceptEdits",
        }),
    )
    .await;
    assert_eq!(status, 200, "start worker: {started}");
    let worker_id = started["id"].as_str().expect("worker id").to_string();

    common::wait_for("first worker spawn", Duration::from_secs(20), || {
        support::call_count(&worker_ws) >= 1 && support::Spawn::read(&worker_ws).is_some()
    })
    .await;
    let pid1 = read_pid(&worker_ws);

    // Seed assistant transcript so detail/UI & receipts have a real transcript on disk.
    common::seed_transcript(
        &managed,
        "-worker-ws",
        &worker_id,
        &[
            json!({
                "type": "user",
                "cwd": worker_ws.to_string_lossy(),
                "timestamp": "2026-12-03T10:00:00.000Z",
                "message": {"role": "user", "content": "turn one"},
            }),
            json!({
                "type": "assistant",
                "cwd": worker_ws.to_string_lossy(),
                "timestamp": "2026-12-03T10:00:05.000Z",
                "message": {"role": "assistant", "content": [{"type": "text", "text": "done one"}]},
            }),
        ],
    );

    let r1 = wait_for_prompts(&leader_dir, 1).await;
    assert!(
        r1[0].contains(&format!(" event=\"turn_end\" subject=\"claude/{worker_id}\"")),
        "expected turn_end for turn 1: {}",
        r1[0]
    );

    // Warm reuse within the 2000 ms grace period: must reuse `pid1` without respawning.
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(droppen_base::procs::alive(pid1), "resident must remain warm inside grace period");
    // Advance transcript length for turn 2 so status-receipt deduplication sees progress.
    common::seed_transcript(
        &managed,
        "-worker-ws",
        &worker_id,
        &[
            json!({
                "type": "user",
                "cwd": worker_ws.to_string_lossy(),
                "timestamp": "2026-12-03T10:00:00.000Z",
                "message": {"role": "user", "content": "turn one"},
            }),
            json!({
                "type": "assistant",
                "cwd": worker_ws.to_string_lossy(),
                "timestamp": "2026-12-03T10:00:05.000Z",
                "message": {"role": "assistant", "content": [{"type": "text", "text": "done one"}]},
            }),
            json!({
                "type": "assistant",
                "cwd": worker_ws.to_string_lossy(),
                "timestamp": "2026-12-03T10:00:08.000Z",
                "message": {"role": "assistant", "content": [{"type": "text", "text": "done two"}]},
            }),
        ],
    );
    let (status, sent2) = http_post_json(
        server.addr,
        "/api/agents/send",
        Some(&token),
        &json!({ "target": format!("claude/{worker_id}"), "message": "turn two warm" }),
    )
    .await;
    assert_eq!(status, 200, "warm send: {sent2}");
    let r2 = wait_for_prompts(&leader_dir, 2).await;
    assert!(
        r2[1].contains(&format!(" event=\"turn_end\" subject=\"claude/{worker_id}\"")),
        "expected turn_end for turn 2: {}",
        r2[1]
    );
    assert_eq!(support::call_count(&worker_ws), 1, "warm reuse must NOT respawn");
    assert_eq!(read_pid(&worker_ws), pid1, "warm reuse must keep the exact same PID");

    // Capture UI status while idle and resident is still alive.
    let (s_before, detail_before) = http_get_json(server.addr, &format!("/api/sessions/claude/{worker_id}"), None).await;
    assert_eq!(s_before, 200);
    assert_eq!(detail_before["summary"]["status"].as_str(), Some("idle"));

    // Wait past the 2000 ms grace period: resident must exit cleanly on its own.
    common::wait_for("idle resident to retire after grace", Duration::from_secs(15), || {
        !droppen_base::procs::alive(pid1)
    })
    .await;

    // Wait across several 100 ms status-poller ticks and verify:
    // 1. ZERO `exit` receipts emitted to `reportTo`
    // 2. UI status & agent activity stay identical to idle (`waiting` / `idle`, not failed/ended)
    tokio::time::sleep(Duration::from_millis(600)).await;
    let all_receipts = prompts(&leader_dir);
    assert_eq!(
        all_receipts.len(),
        2,
        "idle retirement must emit ZERO exit receipts (only the 2 turn_end receipts): {all_receipts:#?}"
    );
    assert!(
        all_receipts.iter().all(|r| !r.contains(" event=\"exit\" ")),
        "spurious exit receipt after idle retire: {all_receipts:#?}"
    );

    let (s_after, detail_after) = http_get_json(server.addr, &format!("/api/sessions/claude/{worker_id}"), None).await;
    assert_eq!(s_after, 200);
    assert!(
        detail_after["summary"]["resident"].is_null(),
        "resident must be cleared after idle exit: {}",
        detail_after["summary"]["resident"]
    );
    assert_eq!(
        detail_after["summary"]["status"].as_str(),
        Some("idle"),
        "UI status must remain idle, not ended/failed: {}",
        detail_after["summary"]
    );
    assert_ne!(
        detail_after["summary"]["injection"]["state"].as_str(),
        Some("failed"),
        "idle retirement must not mark injection failed: {}",
        detail_after["summary"]
    );

    let (a_status, agents_list) = http_get_json(server.addr, "/api/agents", Some(&token)).await;
    assert_eq!(a_status, 200);
    let worker_row = agents_list["agents"]
        .as_array()
        .expect("agents array")
        .iter()
        .find(|a| a["id"].as_str() == Some(worker_id.as_str()))
        .expect("worker in agent list");
    assert_eq!(
        worker_row["activity"].as_str(),
        Some("idle"),
        "agent activity must stay idle after graceful retirement: {worker_row}"
    );

    // Cold `--resume` after idle exit: new PID, preserved model/effort/permission.
    // Append a new transcript line as real Claude CLI does on a new turn so
    // status receipt deduplication sees transcript progress.
    common::seed_transcript(
        &managed,
        "-worker-ws",
        &worker_id,
        &[
            json!({
                "type": "user",
                "cwd": worker_ws.to_string_lossy(),
                "timestamp": "2026-12-03T10:00:00.000Z",
                "message": {"role": "user", "content": "turn one"},
            }),
            json!({
                "type": "assistant",
                "cwd": worker_ws.to_string_lossy(),
                "timestamp": "2026-12-03T10:00:05.000Z",
                "message": {"role": "assistant", "content": [{"type": "text", "text": "done one"}]},
            }),
            json!({
                "type": "assistant",
                "cwd": worker_ws.to_string_lossy(),
                "timestamp": "2026-12-03T10:00:08.000Z",
                "message": {"role": "assistant", "content": [{"type": "text", "text": "done two"}]},
            }),
            json!({
                "type": "assistant",
                "cwd": worker_ws.to_string_lossy(),
                "timestamp": "2026-12-03T10:00:10.000Z",
                "message": {"role": "assistant", "content": [{"type": "text", "text": "done three"}]},
            }),
        ],
    );
    let (status, sent3) = http_post_json(
        server.addr,
        "/api/agents/send",
        Some(&token),
        &json!({ "target": format!("claude/{worker_id}"), "message": "turn three cold resume" }),
    )
    .await;
    assert_eq!(status, 200, "cold resume send: {sent3}");
    common::wait_for("second spawn via cold --resume", Duration::from_secs(20), || {
        support::call_count(&worker_ws) >= 2 && support::Spawn::read(&worker_ws).is_some()
    })
    .await;
    let resumed = support::Spawn::read(&worker_ws).expect("resumed spawn");
    let pid2 = read_pid(&worker_ws);
    assert_ne!(pid2, pid1, "cold resume must launch a fresh CLI process");
    assert_eq!(resumed.flag("--resume"), Some(worker_id.as_str()));
    assert_eq!(resumed.flag("--model"), Some("claude-sonnet-4-6"));
    assert_eq!(resumed.flag("--effort"), Some("high"));
    assert_eq!(resumed.flag("--permission-mode"), Some("acceptEdits"));
    wait_for_prompts(&leader_dir, 3).await;

    // Wait for pid2 to retire cleanly too before testing a real crash.
    common::wait_for("pid2 idle retire", Duration::from_secs(15), || {
        !droppen_base::procs::alive(pid2)
    })
    .await;

    // Real mid-turn crash MUST still emit an error/exit status receipt (contrast with idle retire).
    std::fs::write(worker_ws.join("hold"), b"").expect("hold");
    std::fs::write(worker_ws.join("exit.txt"), b"42").expect("exit.txt");
    let (status, sent4) = http_post_json(
        server.addr,
        "/api/agents/send",
        Some(&token),
        &json!({ "target": format!("claude/{worker_id}"), "message": "turn four crash" }),
    )
    .await;
    assert_eq!(status, 200, "crash turn send: {sent4}");
    common::wait_for("crash spawn", Duration::from_secs(20), || {
        support::call_count(&worker_ws) >= 3
    })
    .await;
    tokio::time::sleep(Duration::from_millis(250)).await;
    release_turn(&worker_ws);
    // Remove `hold` so recovery retries fail cleanly instead of hanging.
    let _ = std::fs::remove_file(worker_ws.join("hold"));

    let r4 = wait_for_prompts(&leader_dir, 4).await;
    assert!(
        r4[3].contains(" event=\"error\" ") || r4[3].contains(" event=\"exit\" "),
        "real mid-turn crash must still emit an error/exit status receipt: {}",
        r4[3]
    );

    server.kill();
}

/// 2. Archiving a Claude session immediately retires its live idle resident
///    without waiting for the 60 s idle grace, rejects archiving while a turn is
///    active, and unarchiving allows cold `--resume` with settings intact.
#[tokio::test]
async fn real_server_archive_retires_immediately_rejects_busy_and_unarchive_resumes() {
    let home = tempfile::tempdir().expect("tempdir");
    let _cleanup = ResidentCleanupGuard::new(home.path());
    let probe = Probe::start_at(home.path()).await;
    let leader_dir = make_dir(home.path(), "leader");
    let ws = make_dir(home.path(), "arch-ws");
    let managed = probe.managed_root();
    probe.seed_session(&managed, LEADER_ID, &leader_dir);
    let secret = probe.bus_secret().await;
    probe.stop().await;

    let path_env = install_custom_claude(home.path());
    let token = droppen_drive::agents::mint_token_with_secret(
        &secret,
        DEFAULT_INSTANCE,
        droppen_sessions::Source::Claude,
        LEADER_ID,
    );

    // 60 s idle grace: only archive itself can make this process exit promptly.
    let server = common::spawn_server(
        home.path(),
        DEFAULT_INSTANCE,
        &[
            ("PATH", &path_env),
            ("DROPPEN_RESIDENT_IDLE_MS", "60000"),
            ("DROPPEN_AGENT_STATUS_POLL_MS", "100"),
        ],
    )
    .await;

    std::fs::write(ws.join("hold"), b"").expect("hold");
    let (status, created) = http_post_json(
        server.addr,
        "/api/sessions/new",
        None,
        &json!({
            "source": "claude",
            "cwd": ws.to_string_lossy(),
            "text": "initial held turn",
            "model": "claude-opus-4-6",
            "effort": "high",
            "permission": "acceptEdits",
        }),
    )
    .await;
    assert_eq!(status, 200, "create session: {created}");
    let id = created["id"].as_str().expect("id").to_string();

    common::wait_for("held spawn", Duration::from_secs(20), || {
        support::call_count(&ws) >= 1 && ws.join("pid.txt").exists()
    })
    .await;
    let pid1 = read_pid(&ws);
    common::seed_transcript(
        &managed,
        "-arch-ws",
        &id,
        &[json!({
            "type": "user",
            "cwd": ws.to_string_lossy(),
            "timestamp": "2026-12-03T10:00:00.000Z",
            "message": {"role": "user", "content": "initial held turn"},
        })],
    );

    // Archiving while turn is running must be rejected with 409 Conflict.
    let (arch_busy_status, arch_busy_body) =
        http_request(server.addr, "POST", &format!("/api/sessions/claude/{id}/archive"), None, None).await;
    assert_eq!(arch_busy_status, 409, "archive while busy must 409: {arch_busy_body}");
    assert!(droppen_base::procs::alive(pid1), "rejected archive must leave resident running");

    // Release turn -> idle.
    let _ = std::fs::remove_file(ws.join("hold"));
    release_turn(&ws);
    common::wait_for("turn idle", Duration::from_secs(15), || {
        // Wait for stdin to finish and process to settle.
        ws.join("stdin.jsonl").exists()
    })
    .await;
    // Poll detail until resident phase is idle.
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        let (s, d) = http_get_json(server.addr, &format!("/api/sessions/claude/{id}"), None).await;
        if s == 200 && d["summary"]["resident"]["phase"].as_str() == Some("idle") {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "never became idle: {d}");
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    // Archive idle session -> returns 200 AND retires resident immediately!
    let (arch_status, arch_body) =
        http_request(server.addr, "POST", &format!("/api/sessions/claude/{id}/archive"), None, None).await;
    assert_eq!(arch_status, 200, "archive idle must 200: {arch_body}");
    assert!(
        !droppen_base::procs::alive(pid1),
        "archived Claude resident (pid {pid1}) must have exited before archive returned"
    );

    // Unarchive via agent bus and cold-resume -> restores all settings.
    let (unarch_status, unarch_body) = http_post_json(
        server.addr,
        "/api/agents/sessions/unarchive",
        Some(&token),
        &json!({ "target": format!("claude/{id}") }),
    )
    .await;
    assert_eq!(unarch_status, 200, "unarchive: {unarch_body}");

    let (send_status, send_body) = http_post_json(
        server.addr,
        &format!("/api/sessions/claude/{id}/message"),
        None,
        &json!({ "text": "after unarchive" }),
    )
    .await;
    assert_eq!(send_status, 200, "send after unarchive: {send_body}");
    common::wait_for("cold resume after unarchive", Duration::from_secs(20), || {
        support::call_count(&ws) >= 2 && support::Spawn::read(&ws).is_some()
    })
    .await;
    let resumed = support::Spawn::read(&ws).expect("resumed spawn");
    assert_eq!(resumed.flag("--resume"), Some(id.as_str()));
    assert_eq!(resumed.flag("--model"), Some("claude-opus-4-6"));
    assert_eq!(resumed.flag("--effort"), Some("high"));
    assert_eq!(resumed.flag("--permission-mode"), Some("acceptEdits"));

    server.kill();
}

/// 3. Exceptions block idle retirement on real `droppen-server` + `session-shim`
///    (zero child-process confounding for task-tracker cases, L11):
///    - Background Bash (`local_bash`) keeps resident alive until `task_notification`.
///    - Background Agent (`local_agent`) keeps resident alive until `task_notification`.
///    - Monitor (`monitor`) keeps resident alive until `task_notification`.
///    - `CronCreate` keeps resident alive until `CronDelete`.
///    - Non-MCP child process (`sleep`) keeps resident alive until child exits.
#[tokio::test]
async fn real_server_exceptions_block_idle_exit_until_cleared() {
    let home = tempfile::tempdir().expect("tempdir");
    let _cleanup = ResidentCleanupGuard::new(home.path());
    let probe = Probe::start_at(home.path()).await;
    let bash_ws = make_dir(home.path(), "bash-ws");
    let agent_ws = make_dir(home.path(), "agent-ws");
    let mon_ws = make_dir(home.path(), "mon-ws");
    let cron_ws = make_dir(home.path(), "cron-ws");
    let child_ws = make_dir(home.path(), "child-ws");
    let managed = probe.managed_root();
    probe.stop().await;

    let path_env = install_custom_claude(home.path());
    let server = common::spawn_server(
        home.path(),
        DEFAULT_INSTANCE,
        &[("PATH", &path_env), ("DROPPEN_RESIDENT_IDLE_MS", "400")],
    )
    .await;

    // (a) Background Bash (single-process fake claude -> ZERO child processes!)
    std::fs::write(bash_ws.join("emit_bg_bash"), b"").expect("emit_bg_bash");
    let (s, c) = http_post_json(
        server.addr,
        "/api/sessions/new",
        None,
        &json!({ "source": "claude", "cwd": bash_ws.to_string_lossy(), "text": "bg bash" }),
    )
    .await;
    assert_eq!(s, 200, "{c}");
    let bash_id = c["id"].as_str().expect("bash id").to_string();
    common::wait_for("bash spawn", Duration::from_secs(20), || bash_ws.join("pid.txt").exists()).await;
    let bash_pid = read_pid(&bash_ws);

    // (b) Background Agent (single-process fake claude -> ZERO child processes!)
    std::fs::write(agent_ws.join("emit_bg_agent"), b"").expect("emit_bg_agent");
    let (s, c) = http_post_json(
        server.addr,
        "/api/sessions/new",
        None,
        &json!({ "source": "claude", "cwd": agent_ws.to_string_lossy(), "text": "bg agent" }),
    )
    .await;
    assert_eq!(s, 200, "{c}");
    let agent_id = c["id"].as_str().expect("agent id").to_string();
    common::wait_for("agent spawn", Duration::from_secs(20), || agent_ws.join("pid.txt").exists()).await;
    let agent_pid = read_pid(&agent_ws);

    // (c) Monitor background task (single-process fake claude -> ZERO child processes!)
    std::fs::write(mon_ws.join("emit_monitor"), b"").expect("emit_monitor");
    let (s, c) = http_post_json(
        server.addr,
        "/api/sessions/new",
        None,
        &json!({ "source": "claude", "cwd": mon_ws.to_string_lossy(), "text": "watch" }),
    )
    .await;
    assert_eq!(s, 200, "{c}");
    let mon_id = c["id"].as_str().expect("mon id").to_string();
    common::wait_for("mon spawn", Duration::from_secs(20), || mon_ws.join("pid.txt").exists()).await;
    let mon_pid = read_pid(&mon_ws);

    // Seed transcripts so `GET /api/sessions/claude/{id}` returns resident state for all 3 task sessions.
    for (slug, id, ws) in [
        ("-bash-ws", bash_id.as_str(), &bash_ws),
        ("-agent-ws", agent_id.as_str(), &agent_ws),
        ("-mon-ws", mon_id.as_str(), &mon_ws),
    ] {
        common::seed_transcript(
            &managed,
            slug,
            id,
            &[json!({
                "type": "user",
                "cwd": ws.to_string_lossy(),
                "timestamp": "2026-12-03T10:00:00.000Z",
                "message": {"role": "user", "content": "bg"},
            })],
        );
    }

    // (d) CronCreate
    std::fs::write(cron_ws.join("emit_cron_create"), b"").expect("emit_cron_create");
    let (s, c) = http_post_json(
        server.addr,
        "/api/sessions/new",
        None,
        &json!({ "source": "claude", "cwd": cron_ws.to_string_lossy(), "text": "schedule" }),
    )
    .await;
    assert_eq!(s, 200, "{c}");
    let cron_id = c["id"].as_str().expect("cron id").to_string();
    common::wait_for("cron spawn", Duration::from_secs(20), || cron_ws.join("pid.txt").exists()).await;
    let cron_pid = read_pid(&cron_ws);
    common::seed_transcript(
        &managed,
        "-cron-ws",
        &cron_id,
        &[json!({
            "type": "user",
            "cwd": cron_ws.to_string_lossy(),
            "timestamp": "2026-12-03T10:00:00.000Z",
            "message": {"role": "user", "content": "schedule"},
        })],
    );

    // (e) Non-MCP child process (`sleep 60`)
    std::fs::write(child_ws.join("emit_child"), b"").expect("emit_child");
    let (s, c) = http_post_json(
        server.addr,
        "/api/sessions/new",
        None,
        &json!({ "source": "claude", "cwd": child_ws.to_string_lossy(), "text": "spawn child" }),
    )
    .await;
    assert_eq!(s, 200, "{c}");
    common::wait_for("child pid written", Duration::from_secs(20), || {
        child_ws.join("child_pid.txt").exists() && child_ws.join("pid.txt").exists()
    })
    .await;
    let child_parent_pid = read_pid(&child_ws);
    let spawned_child_pid: u32 = std::fs::read_to_string(child_ws.join("child_pid.txt"))
        .expect("child_pid.txt")
        .trim()
        .parse()
        .expect("child pid");

    // Verify resident.background == 1 for Background Bash, Background Agent, and Monitor!
    for (label, id) in [("bg_bash", &bash_id), ("bg_agent", &agent_id), ("monitor", &mon_id)] {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let (ds, detail) = http_get_json(server.addr, &format!("/api/sessions/claude/{id}"), None).await;
            if ds == 200
                && detail["summary"]["resident"]["phase"].as_str() == Some("idle")
                && detail["summary"]["resident"]["background"].as_u64() == Some(1)
            {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "{label} never reported background==1: {detail}");
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }

    // Wait 1200 ms (3x idle grace): ALL FIVE must still be alive!
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert!(droppen_base::procs::alive(bash_pid), "Background Bash must block idle retirement");
    assert!(droppen_base::procs::alive(agent_pid), "Background Agent must block idle retirement");
    assert!(droppen_base::procs::alive(mon_pid), "Monitor task must block idle retirement");
    assert!(droppen_base::procs::alive(cron_pid), "CronCreate must block idle retirement");
    assert!(
        droppen_base::procs::alive(child_parent_pid),
        "non-MCP child process must block idle retirement"
    );

    // Clear all five blockers and verify all five retire cleanly!
    std::fs::write(bash_ws.join("finish_bg_bash"), b"").expect("finish_bg_bash");
    std::fs::write(agent_ws.join("finish_bg_agent"), b"").expect("finish_bg_agent");
    std::fs::write(mon_ws.join("finish_monitor"), b"").expect("finish_monitor");
    std::fs::write(cron_ws.join("emit_cron_delete"), b"").expect("emit_cron_delete");
    let (del_s, del_b) = http_post_json(
        server.addr,
        &format!("/api/sessions/claude/{cron_id}/message"),
        None,
        &json!({ "text": "cancel cron" }),
    )
    .await;
    assert_eq!(del_s, 200, "cron delete msg: {del_b}");
    // SAFETY: `spawned_child_pid` is our test's `sleep 60` process.
    unsafe { libc::kill(spawned_child_pid as libc::pid_t, libc::SIGKILL) };

    common::wait_for("all five residents retire once blockers clear", Duration::from_secs(15), || {
        !droppen_base::procs::alive(bash_pid)
            && !droppen_base::procs::alive(agent_pid)
            && !droppen_base::procs::alive(mon_pid)
            && !droppen_base::procs::alive(cron_pid)
            && !droppen_base::procs::alive(child_parent_pid)
    })
    .await;

    server.kill();
}

/// 4. Boot adoption across a real server restart:
///    - Already-archived idle resident retires immediately on startup.
///    - Already-archived resident with active `CronCreate` in shim replay stays alive.
///    - Already-archived resident stuck on a pending `AskUserQuestion` whose
///      transcript is stale retires gracefully and cancels the pending question.
#[tokio::test]
async fn real_server_boot_adopt_archived_idle_cron_and_stale_question() {
    let home = tempfile::tempdir().expect("tempdir");
    let _cleanup = ResidentCleanupGuard::new(home.path());
    let probe = Probe::start_at(home.path()).await;
    let idle_ws = make_dir(home.path(), "boot-idle");
    let cron_ws = make_dir(home.path(), "boot-cron");
    let stale_ws = make_dir(home.path(), "boot-stale");
    let managed = probe.managed_root();
    probe.stop().await;

    let path_env = install_custom_claude(home.path());
    let paths = droppen_instance::paths::Paths::for_instance(home.path().to_path_buf(), DEFAULT_INSTANCE);

    // Server 1 runs with idle exit disabled (simulating pre-PR-2 server).
    let server1 = common::spawn_server(
        home.path(),
        DEFAULT_INSTANCE,
        &[("PATH", &path_env), ("DROPPEN_RESIDENT_IDLE_MS", "0")],
    )
    .await;

    // Start A (idle), B (CronCreate), C (pending AskUserQuestion).
    let (s, a) = http_post_json(
        server1.addr,
        "/api/sessions/new",
        None,
        &json!({ "source": "claude", "cwd": idle_ws.to_string_lossy(), "text": "idle one" }),
    )
    .await;
    assert_eq!(s, 200, "{a}");
    let id_a = a["id"].as_str().expect("id_a").to_string();

    std::fs::write(cron_ws.join("emit_cron_create"), b"").expect("emit_cron_create");
    let (s, b) = http_post_json(
        server1.addr,
        "/api/sessions/new",
        None,
        &json!({ "source": "claude", "cwd": cron_ws.to_string_lossy(), "text": "cron one" }),
    )
    .await;
    assert_eq!(s, 200, "{b}");
    let id_b = b["id"].as_str().expect("id_b").to_string();

    std::fs::write(stale_ws.join("emit_question"), b"").expect("emit_question");
    let (s, c) = http_post_json(
        server1.addr,
        "/api/sessions/new",
        None,
        &json!({ "source": "claude", "cwd": stale_ws.to_string_lossy(), "text": "ask q" }),
    )
    .await;
    assert_eq!(s, 200, "{c}");
    let id_c = c["id"].as_str().expect("id_c").to_string();

    common::wait_for("all three residents started on server 1", Duration::from_secs(20), || {
        idle_ws.join("stdin.jsonl").exists()
            && cron_ws.join("stdin.jsonl").exists()
            && stale_ws.join("stdin.jsonl").exists()
    })
    .await;
    // Wait until A and B are idle and C has registered its pending question.
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        let (_, qs) = http_get_json(server1.addr, &format!("/api/sessions/claude/{id_c}/questions"), None).await;
        let has_q = qs["questions"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|q| q["requestId"].as_str() == Some("req-e2e-q")));
        if has_q {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "question never surfaced: {qs}");
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let pid_a = read_pid(&idle_ws);
    let pid_b = read_pid(&cron_ws);
    let pid_c = read_pid(&stale_ws);

    // Seed transcripts for all three and backdate C's transcript past stale threshold.
    for (slug, id, ws) in [
        ("-boot-idle", id_a.as_str(), &idle_ws),
        ("-boot-cron", id_b.as_str(), &cron_ws),
        ("-boot-stale", id_c.as_str(), &stale_ws),
    ] {
        common::seed_transcript(
            &managed,
            slug,
            id,
            &[json!({
                "type": "user",
                "cwd": ws.to_string_lossy(),
                "timestamp": "2026-12-03T10:00:00.000Z",
                "message": {"role": "user", "content": "hi"},
            })],
        );
    }
    let stale_file = managed.join("projects/-boot-stale").join(format!("{id_c}.jsonl"));
    // Backdate mtime by setting it to 1 hour ago via `touch -t`.
    let status = std::process::Command::new("touch")
        .args(["-t", "202001010000", &stale_file.to_string_lossy()])
        .status()
        .expect("touch backdate");
    assert!(status.success(), "touch backdate failed");

    // Mark all three archived in config DB (simulating pre-PR-2 leftover archived residents).
    for id in [&id_a, &id_b, &id_c] {
        droppen_provider_claude_code::sessions::claude::archive::archive_claude_session(&paths, id)
            .await
            .expect("archive");
    }

    // Kill server 1 and wait for its PID to exit (releasing the instance lock)
    // while leaving shims and fake claude processes alive.
    kill_server_and_wait(&server1).await;
    assert!(droppen_base::procs::alive(pid_a), "shim A must outlive server 1");
    assert!(droppen_base::procs::alive(pid_b), "shim B must outlive server 1");
    assert!(droppen_base::procs::alive(pid_c), "shim C must outlive server 1");

    // Boot server 2: adopts all three shims!
    let server2 = common::spawn_server(
        home.path(),
        DEFAULT_INSTANCE,
        &[
            ("PATH", &path_env),
            ("DROPPEN_RESIDENT_IDLE_MS", "60000"),
            ("DROPPEN_STALE_ARCHIVED_MS", "5000"),
        ],
    )
    .await;

    // A (archived idle) and C (archived stale pending question) must retire promptly!
    common::wait_for("archived idle A and stale C retire on boot adoption", Duration::from_secs(15), || {
        !droppen_base::procs::alive(pid_a) && !droppen_base::procs::alive(pid_c)
    })
    .await;

    // B (archived with active CronCreate in shim replay) must stay ALIVE!
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        droppen_base::procs::alive(pid_b),
        "adopted archived session with active CronCreate must remain alive"
    );

    // Verify C's pending question was transitioned to "cancelled".
    let (qs_status, qs_after) =
        http_get_json(server2.addr, &format!("/api/sessions/claude/{id_c}/questions"), None).await;
    assert_eq!(qs_status, 200);
    let q_state = qs_after["questions"]
        .as_array()
        .and_then(|arr| arr.iter().find(|q| q["requestId"].as_str() == Some("req-e2e-q")))
        .and_then(|q| q["state"].as_str());
    assert_eq!(
        q_state,
        Some("cancelled"),
        "stale archived retirement must cancel pending questions: {qs_after}"
    );

    server2.kill();
}

/// 5. A message arriving while the resident is mid-retirement (`retiring == true`,
///    stdin already closed, process still exiting) parks cleanly and cold-resumes
///    on pass 2 with zero lost message or `ClaimError::Busy`.
#[tokio::test]
async fn real_server_send_racing_idle_retire_cold_resumes_cleanly() {
    let home = tempfile::tempdir().expect("tempdir");
    let _cleanup = ResidentCleanupGuard::new(home.path());
    let probe = Probe::start_at(home.path()).await;
    let ws = make_dir(home.path(), "race-ws");
    let managed = probe.managed_root();
    probe.stop().await;

    let path_env = install_custom_claude(home.path());
    // Delay exit by 500 ms after stdin EOF so our send reliably hits `self.retiring == true`.
    std::fs::write(ws.join("eof_delay.txt"), b"0.5").expect("eof_delay");

    let server = common::spawn_server(
        home.path(),
        DEFAULT_INSTANCE,
        &[("PATH", &path_env), ("DROPPEN_RESIDENT_IDLE_MS", "300")],
    )
    .await;

    let (s, created) = http_post_json(
        server.addr,
        "/api/sessions/new",
        None,
        &json!({
            "source": "claude",
            "cwd": ws.to_string_lossy(),
            "text": "turn one",
            "model": "claude-sonnet-4-6",
            "effort": "high",
            "permission": "auto",
        }),
    )
    .await;
    assert_eq!(s, 200, "{created}");
    let id = created["id"].as_str().expect("id").to_string();

    common::wait_for("first spawn", Duration::from_secs(20), || ws.join("pid.txt").exists()).await;
    let pid1 = read_pid(&ws);
    common::seed_transcript(
        &managed,
        "-race-ws",
        &id,
        &[json!({
            "type": "user",
            "cwd": ws.to_string_lossy(),
            "timestamp": "2026-12-03T10:00:00.000Z",
            "message": {"role": "user", "content": "turn one"},
        })],
    );

    // Wait until idle retirement closes stdin (`eof_seen` appears while `pid1` is still sleeping 500 ms).
    common::wait_for("retire stdin EOF reached", Duration::from_secs(15), || {
        ws.join("eof_seen").exists()
    })
    .await;
    assert!(droppen_base::procs::alive(pid1), "pid1 should still be mid-exit during race window");

    // Fire a message directly into the retiring window!
    let _ = std::fs::remove_file(ws.join("eof_delay.txt"));
    assert!(
        !ws.join("eof_slept").exists(),
        "the racing send must go out while pid1 is still in its exit delay"
    );
    let (send_status, send_body) = http_post_json(
        server.addr,
        &format!("/api/sessions/claude/{id}/message"),
        None,
        &json!({ "text": "racing message during retire" }),
    )
    .await;
    assert_eq!(send_status, 200, "racing send must succeed cleanly: {send_body}");

    // Verify cold `--resume` launched a second process and received the racing message!
    common::wait_for("second cold-resumed spawn received racing message", Duration::from_secs(20), || {
        support::call_count(&ws) >= 2
            && std::fs::read_to_string(ws.join("stdin.jsonl"))
                .unwrap_or_default()
                .contains("racing message during retire")
    })
    .await;
    // pid1 exited by serving its whole delay rather than early, so the window
    // the send was aimed at really stayed open.
    assert!(ws.join("eof_slept").exists(), "pid1 must sit out its exit delay before the cold resume");
    let resumed = support::Spawn::read(&ws).expect("resumed spawn");
    assert_eq!(resumed.flag("--resume"), Some(id.as_str()));
    assert_eq!(resumed.flag("--model"), Some("claude-sonnet-4-6"));
    assert_eq!(resumed.flag("--effort"), Some("high"));
    assert_eq!(resumed.flag("--permission-mode"), Some("auto"));

    server.kill();
}

/// 6. H2 E2E: `ScheduleWakeup` and `/loop` survive both a background-task
///    completion spontaneous turn AND a server restart replay followed by a
///    completed user turn on real `droppen-server` + `session-shim`.
#[tokio::test]
async fn real_server_schedule_wakeup_and_loop_survive_spontaneous_turn_and_restart() {
    let home = tempfile::tempdir().expect("tempdir");
    let _cleanup = ResidentCleanupGuard::new(home.path());
    let probe = Probe::start_at(home.path()).await;
    let bg_wk_ws = make_dir(home.path(), "bg-wk-ws");
    let loop_ws = make_dir(home.path(), "loop-ws");
    let managed = probe.managed_root();
    probe.stop().await;

    let path_env = install_custom_claude(home.path());
    let server1 = common::spawn_server(
        home.path(),
        DEFAULT_INSTANCE,
        &[("PATH", &path_env), ("DROPPEN_RESIDENT_IDLE_MS", "350")],
    )
    .await;

    // Session A: background task + ScheduleWakeup(60s).
    std::fs::write(bg_wk_ws.join("emit_bg_and_wakeup"), b"").expect("emit_bg_and_wakeup");
    let (s, a) = http_post_json(
        server1.addr,
        "/api/sessions/new",
        None,
        &json!({ "source": "claude", "cwd": bg_wk_ws.to_string_lossy(), "text": "run tests then wake" }),
    )
    .await;
    assert_eq!(s, 200, "{a}");
    common::wait_for("session A spawned", Duration::from_secs(20), || {
        bg_wk_ws.join("pid.txt").exists() && bg_wk_ws.join("stdin.jsonl").exists()
    })
    .await;
    let pid_a = read_pid(&bg_wk_ws);

    // Finish background task -> emits `task_notification` (background=0) + spontaneous turn!
    std::fs::write(bg_wk_ws.join("finish_bg_wk"), b"").expect("finish_bg_wk");
    common::wait_for("spontaneous turn completed", Duration::from_secs(15), || {
        bg_wk_ws.join("spontaneous_done").exists()
    })
    .await;
    // Wait >3x idle grace (350 ms): Session A MUST stay alive because ScheduleWakeup was NOT cleared!
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert!(
        droppen_base::procs::alive(pid_a),
        "H2 E2E: ScheduleWakeup must survive a background-task completion spontaneous turn"
    );

    // Session B: ScheduleWakeup(60s) on turn 1, followed by a normal user turn 2, then real server restart!
    std::fs::write(loop_ws.join("emit_wakeup"), b"").expect("emit_wakeup");
    let (s, b) = http_post_json(
        server1.addr,
        "/api/sessions/new",
        None,
        &json!({ "source": "claude", "cwd": loop_ws.to_string_lossy(), "text": "/loop check" }),
    )
    .await;
    assert_eq!(s, 200, "{b}");
    let id_b = b["id"].as_str().expect("id_b").to_string();
    common::wait_for("session B turn 1", Duration::from_secs(20), || {
        loop_ws.join("pid.txt").exists() && loop_ws.join("stdin.jsonl").exists()
    })
    .await;
    let pid_b = read_pid(&loop_ws);
    common::seed_transcript(
        &managed,
        "-loop-ws",
        &id_b,
        &[json!({
            "type": "user",
            "cwd": loop_ws.to_string_lossy(),
            "timestamp": "2026-12-03T10:00:00.000Z",
            "message": {"role": "user", "content": "/loop check"},
        })],
    );

    // Send a second user turn onto Session B so replay sees ScheduleWakeup followed by a user turn.
    let (s2, b2) = http_post_json(
        server1.addr,
        &format!("/api/sessions/claude/{id_b}/message"),
        None,
        &json!({ "text": "normal follow-up user turn" }),
    )
    .await;
    assert_eq!(s2, 200, "turn 2: {b2}");
    common::wait_for("session B turn 2 read", Duration::from_secs(15), || {
        std::fs::read_to_string(loop_ws.join("stdin.jsonl"))
            .unwrap_or_default()
            .contains("normal follow-up user turn")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(150)).await;

    // Restart server (wait for server1 to exit & release instance lock before booting server2).
    kill_server_and_wait(&server1).await;
    assert!(droppen_base::procs::alive(pid_b), "shim B must survive server restart");
    let server2 = common::spawn_server(
        home.path(),
        DEFAULT_INSTANCE,
        &[("PATH", &path_env), ("DROPPEN_RESIDENT_IDLE_MS", "350")],
    )
    .await;

    // Wait >3x idle grace after adoption: Session B MUST stay alive!
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert!(
        droppen_base::procs::alive(pid_b),
        "H2 E2E: ScheduleWakeup / /loop must survive server restart replay + subsequent user turn"
    );

    server2.kill();
}

/// 7. M1 E2E: A message racing an in-flight `archive` request on real
///    `droppen-server` is rejected and NEVER cold-starts a fresh resident onto
///    the archived session.
#[tokio::test]
async fn real_server_archive_race_rejects_send_and_leaves_no_resident() {
    let home = tempfile::tempdir().expect("tempdir");
    let _cleanup = ResidentCleanupGuard::new(home.path());
    let probe = Probe::start_at(home.path()).await;
    let ws = make_dir(home.path(), "arch-race-ws");
    let managed = probe.managed_root();
    probe.stop().await;

    let path_env = install_custom_claude(home.path());
    std::fs::write(ws.join("eof_delay.txt"), b"0.5").expect("eof_delay");

    let server = common::spawn_server(
        home.path(),
        DEFAULT_INSTANCE,
        &[("PATH", &path_env), ("DROPPEN_RESIDENT_IDLE_MS", "60000")],
    )
    .await;

    let (s, created) = http_post_json(
        server.addr,
        "/api/sessions/new",
        None,
        &json!({ "source": "claude", "cwd": ws.to_string_lossy(), "text": "hello" }),
    )
    .await;
    assert_eq!(s, 200, "{created}");
    let id = created["id"].as_str().expect("id").to_string();
    common::wait_for("initial spawn", Duration::from_secs(20), || {
        ws.join("pid.txt").exists() && ws.join("stdin.jsonl").exists()
    })
    .await;
    let pid1 = read_pid(&ws);
    common::seed_transcript(
        &managed,
        "-arch-race-ws",
        &id,
        &[json!({
            "type": "user",
            "cwd": ws.to_string_lossy(),
            "timestamp": "2026-12-03T10:00:00.000Z",
            "message": {"role": "user", "content": "hello"},
        })],
    );
    // Wait for resident to reach idle.
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        let (ds, detail) = http_get_json(server.addr, &format!("/api/sessions/claude/{id}"), None).await;
        if ds == 200 && detail["summary"]["resident"]["phase"].as_str() == Some("idle") {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "never idle: {detail}");
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    // Start archive in background (closes stdin and waits ~500 ms for pid1 to exit).
    let addr = server.addr;
    let arch_id = id.clone();
    let archive_task = tokio::spawn(async move {
        http_request(addr, "POST", &format!("/api/sessions/claude/{arch_id}/archive"), None, None).await
    });

    common::wait_for("archive closed stdin", Duration::from_secs(15), || ws.join("eof_seen").exists()).await;
    assert!(droppen_base::procs::alive(pid1), "pid1 should still be exiting during archive window");

    // Fire a concurrent message straight into the archive window!
    let (send_status, send_body) = http_post_json(
        server.addr,
        &format!("/api/sessions/claude/{id}/message"),
        None,
        &json!({ "text": "racing archive send" }),
    )
    .await;
    assert_ne!(
        send_status, 200,
        "M1 E2E: message racing archive retirement must NOT succeed: {send_body}"
    );

    let (arch_status, arch_body) = archive_task.await.expect("archive join");
    assert_eq!(arch_status, 200, "archive must complete 200: {arch_body}");
    assert!(!droppen_base::procs::alive(pid1), "original resident must have exited");
    assert_eq!(
        support::call_count(&ws),
        1,
        "M1 E2E: racing send must NOT cold-start a fresh resident onto archived session"
    );

    server.kill();
}

/// 8. M3 + L7 E2E: Boot adoption of >8 archived residents (including 2 wedged
///    processes ignoring `SIGTERM`):
///    - The 2 wedged residents hit `SIGTERM` timeout, release their boot
///      semaphore permits (no starvation!), and NEVER get `SIGKILL`.
///    - All 8 cooperative archived residents retire cleanly.
///    - Sending to a wedged resident returns a bounded error (never hangs!).
#[tokio::test]
async fn real_server_boot_concurrency_and_sigterm_timeout() {
    let home = tempfile::tempdir().expect("tempdir");
    let _cleanup = ResidentCleanupGuard::new(home.path());
    let probe = Probe::start_at(home.path()).await;
    let managed = probe.managed_root();
    probe.stop().await;

    let path_env = install_custom_claude(home.path());
    let paths = droppen_instance::paths::Paths::for_instance(home.path().to_path_buf(), DEFAULT_INSTANCE);

    // Server 1 starts 6 sessions (2 ignoring SIGTERM + 4 normal) with idle exit disabled.
    // On Server 2 we set `DROPPEN_BOOT_RETIRE_CONCURRENCY=2` so the 2 wedged residents
    // saturate ALL boot semaphore slots; the 4 cooperative residents can only retire if
    // the wedged residents release their permits on SIGTERM timeout (T3).
    let server1 = common::spawn_server(
        home.path(),
        DEFAULT_INSTANCE,
        &[("PATH", &path_env), ("DROPPEN_RESIDENT_IDLE_MS", "0")],
    )
    .await;

    let mut wedged = Vec::new();
    let mut normal = Vec::new();
    for i in 0..6 {
        let ws = make_dir(home.path(), &format!("boot-conc-{i}"));
        if i < 2 {
            std::fs::write(ws.join("ignore_sigterm"), b"").expect("ignore_sigterm");
        }
        let (s, c) = http_post_json(
            server1.addr,
            "/api/sessions/new",
            None,
            &json!({ "source": "claude", "cwd": ws.to_string_lossy(), "text": format!("boot {i}") }),
        )
        .await;
        assert_eq!(s, 200, "create {i}: {c}");
        let id = c["id"].as_str().expect("id").to_string();
        if i < 2 {
            wedged.push((id, ws));
        } else {
            normal.push((id, ws));
        }
    }

    common::wait_for("all 6 residents spawned on server 1", Duration::from_secs(25), || {
        wedged
            .iter()
            .chain(normal.iter())
            .all(|(_, ws)| ws.join("pid.txt").exists() && ws.join("stdin.jsonl").exists())
    })
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    let wedged_pids: Vec<(String, u32)> = wedged.iter().map(|(id, ws)| (id.clone(), read_pid(ws))).collect();
    let normal_pids: Vec<(String, u32)> = normal.iter().map(|(id, ws)| (id.clone(), read_pid(ws))).collect();

    // Seed transcripts & archive all 6 sessions on disk.
    for (i, (id, ws)) in wedged.iter().chain(normal.iter()).enumerate() {
        common::seed_transcript(
            &managed,
            &format!("-boot-conc-{i}"),
            id,
            &[json!({
                "type": "user",
                "cwd": ws.to_string_lossy(),
                "timestamp": "2026-12-03T10:00:00.000Z",
                "message": {"role": "user", "content": "hi"},
            })],
        );
        droppen_provider_claude_code::sessions::claude::archive::archive_claude_session(&paths, id)
            .await
            .expect("archive");
    }

    kill_server_and_wait(&server1).await;

    // Server 2 adopts all 6 archived shims with `DROPPEN_BOOT_RETIRE_CONCURRENCY=2`
    // and short close/term grace so the 2 wedged residents saturate all 2 slots, time
    // out, and release their permits so all 4 cooperative residents retire!
    let server2 = common::spawn_server(
        home.path(),
        DEFAULT_INSTANCE,
        &[
            ("PATH", &path_env),
            ("DROPPEN_RESIDENT_IDLE_MS", "60000"),
            ("DROPPEN_CLOSE_GRACE_MS", "200"),
            ("DROPPEN_RETIRE_TERM_GRACE_MS", "300"),
            ("DROPPEN_BOOT_RETIRE_CONCURRENCY", "2"),
        ],
    )
    .await;

    // All 4 cooperative archived residents must retire cleanly despite 2 wedged residents
    // saturating all 2 concurrency permits!
    common::wait_for("all 4 normal archived residents retire after semaphore release", Duration::from_secs(20), || {
        normal_pids.iter().all(|(_, pid)| !droppen_base::procs::alive(*pid))
    })
    .await;

    // Wait for the 2 wedged processes to see stdin EOF + SIGTERM timeout (still alive because no SIGKILL!).
    common::wait_for("wedged residents saw EOF", Duration::from_secs(10), || {
        wedged.iter().all(|(_, ws)| ws.join("eof_seen").exists())
    })
    .await;
    tokio::time::sleep(Duration::from_millis(700)).await;
    for (id, pid) in &wedged_pids {
        assert!(
            droppen_base::procs::alive(*pid),
            "M3 E2E: wedged resident {id} (pid {pid}) must NOT be SIGKILLed"
        );
    }

    // Sending to a wedged resident must return a bounded error (never hang forever!).
    let wedged_id = &wedged_pids[0].0;
    let wedged_path = format!("/api/sessions/claude/{wedged_id}/message");
    let wedged_payload = json!({ "text": "ping wedged" });
    let send_fut = http_post_json(server2.addr, &wedged_path, None, &wedged_payload);
    let (ws_status, ws_body) = tokio::time::timeout(Duration::from_secs(5), send_fut)
        .await
        .expect("M3 E2E: send to wedged resident must return in bounded time, not hang");
    assert_ne!(ws_status, 200, "send to wedged resident must fail with error: {ws_body}");

    server2.kill();
}

/// 9. N3 E2E: Archiving a live Claude session with an active session-only
///    `CronCreate` job succeeds (200 OK), gracefully exits the resident, and
///    reports `cancelledScheduledTasks` in the archive API response.
#[tokio::test]
async fn real_server_archive_cancels_scheduled_tasks_and_reports_them() {
    let home = tempfile::tempdir().expect("tempdir");
    let _cleanup = ResidentCleanupGuard::new(home.path());
    let probe = Probe::start_at(home.path()).await;
    let leader_dir = make_dir(home.path(), "arch-leader");
    let ws = make_dir(home.path(), "arch-cron-ws");
    let managed = probe.managed_root();
    probe.seed_session(&managed, LEADER_ID, &leader_dir);
    let secret = probe.bus_secret().await;
    probe.stop().await;

    let path_env = install_custom_claude(home.path());
    std::fs::write(ws.join("emit_cron_create"), b"").expect("emit_cron_create");
    std::fs::write(ws.join("emit_secret_child"), b"").expect("emit_secret_child");

    let server = common::spawn_server(
        home.path(),
        DEFAULT_INSTANCE,
        &[("PATH", &path_env), ("DROPPEN_RESIDENT_IDLE_MS", "60000")],
    )
    .await;

    let (s, created) = http_post_json(
        server.addr,
        "/api/sessions/new",
        None,
        &json!({ "source": "claude", "cwd": ws.to_string_lossy(), "text": "schedule ping" }),
    )
    .await;
    assert_eq!(s, 200, "{created}");
    let id = created["id"].as_str().expect("id").to_string();
    common::wait_for("spawned", Duration::from_secs(20), || {
        ws.join("pid.txt").exists() && ws.join("stdin.jsonl").exists() && ws.join("child_pid.txt").exists()
    })
    .await;
    let pid = read_pid(&ws);
    let child_pid: u32 = std::fs::read_to_string(ws.join("child_pid.txt"))
        .expect("child_pid.txt")
        .trim()
        .parse()
        .expect("child pid");
    common::seed_transcript(
        &managed,
        "-arch-cron-ws",
        &id,
        &[json!({
            "type": "user",
            "cwd": ws.to_string_lossy(),
            "timestamp": "2026-12-03T10:00:00.000Z",
            "message": {"role": "user", "content": "schedule ping"},
        })],
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        let (ds, detail) = http_get_json(server.addr, &format!("/api/sessions/claude/{id}"), None).await;
        if ds == 200 && detail["summary"]["resident"]["phase"].as_str() == Some("idle") {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "never idle: {detail}");
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    // Archive via the agent-bus endpoint so we verify BOTH the API response
    // AND the persisted `agent_audit_log` row in `state.db` (N4 + N5 + L-6).
    let token = droppen_drive::agents::mint_token_with_secret(
        &secret,
        DEFAULT_INSTANCE,
        droppen_sessions::Source::Claude,
        LEADER_ID,
    );
    let arch_req_body = json!({
        "target": format!("claude/{id}"),
        "reason": "e2e archive cleanup check"
    })
    .to_string();
    let (arch_status, arch_body) = http_request(
        server.addr,
        "POST",
        "/api/agents/sessions/archive",
        Some(&token),
        Some(&arch_req_body),
    )
    .await;
    assert_eq!(arch_status, 200, "N3 E2E: archive with active cron+child must succeed: {arch_body}");
    let parsed: Value = serde_json::from_str(&arch_body).expect("json");
    assert_eq!(parsed["archived"], json!(true));
    assert_eq!(parsed["cancelledScheduledTasks"], json!(["cron-e2e-1 (*/5 * * * *)"]));
    let terminated = parsed["terminatedChildren"]
        .as_array()
        .expect("terminatedChildren array");
    assert!(
        terminated.iter().any(|v| v
            .as_str()
            .is_some_and(|s| s.starts_with(&format!("pid {child_pid}: ")))),
        "N4/N5/L4-4 E2E: terminatedChildren must contain basename-only label for child {child_pid}: {parsed}"
    );
    assert!(
        !arch_body.contains("ghp_e2e_secret_token") && !arch_body.contains("hunter2"),
        "N4 E2E: archive response must never leak child command secrets: {arch_body}"
    );
    common::wait_for("resident exited on archive", Duration::from_secs(15), || {
        !droppen_base::procs::alive(pid)
    })
    .await;
    assert!(
        !droppen_base::procs::alive(child_pid),
        "N5 E2E: same-pgid child must have been stopped via SIGTERM on archive"
    );

    // N4 E2E: verify `agent_audit_log` in instance `state.db` records counts cleanly and ZERO secrets.
    let db = rusqlite::Connection::open(
        home.path().join(".local/share/remote-hand/instances/default/state.db"),
    )
    .expect("instance state.db");
    let (summary, reason): (String, Option<String>) = db
        .query_row(
            "SELECT summary, reason FROM agent_audit_log WHERE action = 'archive_session' ORDER BY id DESC LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("audit row");
    assert!(
        summary.contains("cancelled_scheduled=1")
            && summary.contains(&format!("terminated_children={}", terminated.len()))
            && summary.contains("surviving_children=0"),
        "audit summary: {summary}"
    );
    let combined = format!("{summary} {}", reason.unwrap_or_default());
    assert!(!combined.contains("ghp_e2e_secret_token"), "N4: Bearer leaked in audit_log: {combined}");
    assert!(!combined.contains("hunter2"), "N4: URL password leaked in audit_log: {combined}");

    server.kill();
}
