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

/// Custom POSIX fake `claude` binary used only by the real `droppen-server`
/// processes spawned inside these tests (prepended to `PATH` per server).
const RETIRE_FAKE_CLAUDE: &str = r#"#!/bin/sh
dir=$(/bin/pwd 2>/dev/null) || dir="$PWD"
root="$dir"
while [ "$root" != "/" ] && [ ! -f "$root/.rh-test-root" ]; do root=$(dirname "$root"); done
[ -f "$root/.rh-test-root" ] || exit 97

rm -f "$dir/spawn.done"
: > "$dir/argv.tmp"
for arg in "$@"; do printf '%s\0' "$arg" >> "$dir/argv.tmp"; done
env > "$dir/env.tmp"
mv "$dir/argv.tmp" "$dir/argv.bin"
mv "$dir/env.tmp" "$dir/env.txt"
printf '%s\n' "$$" > "$dir/pid.tmp"
mv "$dir/pid.tmp" "$dir/pid.txt"
echo call >> "$dir/calls.txt"
: > "$dir/spawn.done"

session=""
previous=""
for arg in "$@"; do
  case "$previous" in
    --resume|--session-id) session="$arg" ;;
  esac
  previous="$arg"
done

printf '%s\n' '{"type":"system","subtype":"hook_started"}'
printf '{"type":"system","subtype":"init","session_id":"%s","model":"claude-sonnet-4-6"}\n' "$session"

while IFS= read -r line; do
  printf '%s\n' "$line" >> "$dir/stdin.jsonl"
  case "$line" in
    *control_request*)
      printf '%s\n' '{"type":"control_response","response":{"subtype":"success"}}'
      continue ;;
  esac
  if [ -f "$dir/hold" ]; then
    n=0
    while [ ! -f "$dir/go" ]; do
      [ -d "$dir" ] && kill -0 "$PPID" 2>/dev/null || exit 97
      [ "$n" -lt 6000 ] || exit 97
      sleep 0.02
      n=$((n + 1))
    done
    rm -f "$dir/go"
  fi
  if [ -f "$dir/exit.txt" ]; then
    code=$(cat "$dir/exit.txt")
    rm -f "$dir/exit.txt"
    exit "$code"
  fi
  if [ -f "$dir/emit_question" ]; then
    rm -f "$dir/emit_question"
    printf '%s\n' '{"type":"control_request","request_id":"req-e2e-q","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","tool_use_id":"tu-e2e-q","input":{"questions":[{"question":"continue?","header":"Q","options":[{"label":"Yes","description":"go"}],"multiSelect":false}]}}}'
    # Block waiting for an answer until stdin closes or killed.
    while IFS= read -r ans; do
      printf '%s\n' "$ans" >> "$dir/stdin.jsonl"
    done
    exit 0
  fi
  if [ -f "$dir/emit_monitor" ]; then
    rm -f "$dir/emit_monitor"
    printf '%s\n' '{"type":"system","subtype":"task_started","task_id":"mon-e2e","task_type":"monitor","description":"watch build"}'
    (
      n=0
      while [ ! -f "$dir/finish_monitor" ]; do
        [ -d "$dir" ] && kill -0 "$PPID" 2>/dev/null || exit 0
        [ "$n" -lt 6000 ] || exit 0
        sleep 0.02
        n=$((n + 1))
      done
      printf '%s\n' '{"type":"system","subtype":"task_notification","task_id":"mon-e2e","status":"completed"}'
    ) &
  fi
  if [ -f "$dir/emit_cron_create" ]; then
    rm -f "$dir/emit_cron_create"
    printf '%s\n' '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"tu-cc","name":"CronCreate","input":{"cron":"*/5 * * * *","prompt":"ping","recurring":true}}]}}'
    printf '%s\n' '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu-cc","content":"{\"id\":\"cron-e2e-1\"}"}]}}'
  fi
  if [ -f "$dir/emit_cron_delete" ]; then
    rm -f "$dir/emit_cron_delete"
    printf '%s\n' '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"tu-cd","name":"CronDelete","input":{"id":"cron-e2e-1"}}]}}'
    printf '%s\n' '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu-cd","content":"deleted"}]}}'
  fi
  if [ -f "$dir/emit_child" ]; then
    rm -f "$dir/emit_child"
    sleep 60 &
    printf '%s\n' "$!" > "$dir/child_pid.txt"
  fi
  printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"ok"}'
done

if [ -f "$dir/eof_delay.txt" ]; then
  touch "$dir/eof_seen"
  sleep "$(cat "$dir/eof_delay.txt")"
fi
exit 0
"#;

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
            ("DROPPEN_RESIDENT_IDLE_MS", "2000"),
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

/// 3. Exceptions block idle retirement on real `droppen-server` + `session-shim`:
///    - Monitor background task keeps resident alive until `task_notification`.
///    - `CronCreate` keeps resident alive until `CronDelete`.
///    - Non-MCP child process (`sleep`) keeps resident alive until child exits.
#[tokio::test]
async fn real_server_exceptions_block_idle_exit_until_cleared() {
    let home = tempfile::tempdir().expect("tempdir");
    let probe = Probe::start_at(home.path()).await;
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

    // (a) Monitor background task
    std::fs::write(mon_ws.join("emit_monitor"), b"").expect("emit_monitor");
    let (s, c) = http_post_json(
        server.addr,
        "/api/sessions/new",
        None,
        &json!({ "source": "claude", "cwd": mon_ws.to_string_lossy(), "text": "watch" }),
    )
    .await;
    assert_eq!(s, 200, "{c}");
    common::wait_for("mon spawn", Duration::from_secs(20), || mon_ws.join("pid.txt").exists()).await;
    let mon_pid = read_pid(&mon_ws);

    // (b) CronCreate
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

    // (c) Non-MCP child process (`sleep 60`)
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

    // Wait 1200 ms (3x idle grace): ALL THREE must still be alive!
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert!(droppen_base::procs::alive(mon_pid), "Monitor task must block idle retirement");
    assert!(droppen_base::procs::alive(cron_pid), "CronCreate must block idle retirement");
    assert!(
        droppen_base::procs::alive(child_parent_pid),
        "non-MCP child process must block idle retirement"
    );

    // Clear all three blockers and verify all three retire cleanly!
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

    common::wait_for("all three residents retire once blockers clear", Duration::from_secs(15), || {
        !droppen_base::procs::alive(mon_pid)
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

    // Kill server 1 (leaving shims and fake claude processes alive).
    server1.kill();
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
    let resumed = support::Spawn::read(&ws).expect("resumed spawn");
    assert_eq!(resumed.flag("--resume"), Some(id.as_str()));
    assert_eq!(resumed.flag("--model"), Some("claude-sonnet-4-6"));
    assert_eq!(resumed.flag("--effort"), Some("high"));
    assert_eq!(resumed.flag("--permission-mode"), Some("auto"));

    server.kill();
}
