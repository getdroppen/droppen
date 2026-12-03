//! Cold-resume fidelity, end to end: real `droppen-server` + real `session-shim`
//! + fake `claude` CLI across process exits and cold `--resume` spawns.
//!
//! Covers:
//! 1. Persisting `model`, `effort`, and `permission` on `start_session`,
//!    `start_agent_session`, and `deliver_message`, and replaying all three on
//!    cold `--resume`.
//! 2. In-session `/model <id>` surviving an immediate post-turn process exit
//!    and cold `--resume` without clobbering `effort` or `permission`.
//! 3. Retaining settings for sessions older than the 300-entry bulk list cap.
//! 4. `@agentName` addressing surviving process exit (dead `<pid>.json`) and
//!    remaining stable on the agent bus when cold `--resume` produces a new
//!    derived `<pid>.json` name (while accepting both old and new names).
//! 5. Fast post-turn resident exit against a real standalone `droppen-server`
//!    binary with active status polling emitting `turn_end` and zero spurious
//!    `exit` receipts.

use crate::support;

use std::path::Path;
use std::time::Duration;

use droppen_instance::instance::DEFAULT_INSTANCE;
use serde_json::{json, Value};
use support::{common, plan_held_cli, prompts, release_turn, wait_for_prompts, Probe};

const CALLER_ID: &str = "eeeeeeee-1111-4111-8111-eeeeeeeeeeee";
const OLD_SESSION_ID: &str = "eeeeeeee-2222-4222-8222-eeeeeeeeeeee";

fn own_dir(probe: &Probe, name: &str) -> std::path::PathBuf {
    let dir = probe.home.join(name);
    std::fs::create_dir_all(&dir).expect("session dir");
    dir
}

/// Wait until a session has no live resident (`summary.resident == null`).
async fn wait_resident_gone(probe: &Probe, id: &str) {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        let detail = probe.get_json(&format!("/api/sessions/claude/{id}")).await;
        if detail["summary"]["resident"].is_null() {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "resident for claude/{id} never exited: {}",
            detail["summary"]["resident"]
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

/// Write a real `<managed_root>/sessions/<pid>.json` matching Claude Code's
/// live peer-name registration format.
fn write_live_session_reg(managed_root: &Path, pid: u32, session_id: &str, cwd: &Path, name: &str) -> std::path::PathBuf {
    let dir = managed_root.join("sessions");
    std::fs::create_dir_all(&dir).expect("sessions reg dir");
    let path = dir.join(format!("{pid}.json"));
    let body = json!({
        "pid": pid,
        "sessionId": session_id,
        "cwd": cwd.to_string_lossy(),
        "name": name,
        "nameSource": "derived",
    });
    std::fs::write(&path, body.to_string()).expect("write live reg");
    path
}

fn read_pid(dir: &Path) -> u32 {
    std::fs::read_to_string(dir.join("pid.txt"))
        .expect("pid.txt")
        .trim()
        .parse()
        .expect("numeric pid")
}

/// 1. `start_agent_session` and `POST /api/sessions/new` both persist `model`,
///    `effort`, and `permission`; after the resident exits cleanly, cold
///    `--resume` via either the agent bus or `/message` restores all three.
#[tokio::test]
async fn cold_resume_preserves_model_effort_and_permission_across_start_and_send() {
    let probe = Probe::start().await;
    let caller_dir = own_dir(&probe, "caller");
    let agent_ws = own_dir(&probe, "agent-ws");
    let ui_ws = own_dir(&probe, "ui-ws");
    probe.seed_session(&probe.managed_root(), CALLER_ID, &caller_dir);

    // Path A: started via agent bus (`POST /api/agents/sessions`).
    std::fs::write(agent_ws.join("exit_after_turn"), b"").expect("exit_after_turn");
    let (status, started) = probe
        .send_as_agent(
            CALLER_ID,
            "POST",
            "/api/agents/sessions",
            json!({
                "cwd": agent_ws.to_string_lossy(),
                "initialPrompt": "initial task",
                "model": "claude-sonnet-4-6",
                "effort": "high",
                "permission": "acceptEdits",
            }),
        )
        .await;
    assert_eq!(status, 200, "{started}");
    let agent_id = started["id"].as_str().expect("id").to_string();
    let first = probe.wait_for_spawn_number(&agent_ws, 1).await;
    assert_eq!(first.flag("--model"), Some("claude-sonnet-4-6"));
    assert_eq!(first.flag("--effort"), Some("high"));
    assert_eq!(first.flag("--permission-mode"), Some("acceptEdits"));
    // Seed a transcript as real Claude CLI writes one so the session stays
    // discoverable after its resident exits cleanly.
    probe.seed_session(&probe.managed_root(), &agent_id, &agent_ws);
    wait_resident_gone(&probe, &agent_id).await;

    // Cold resume via agent bus (carries NO model/effort/permission flags).
    let (status, sent) = probe
        .send_as_agent(
            CALLER_ID,
            "POST",
            "/api/agents/send",
            json!({ "target": format!("claude/{agent_id}"), "message": "follow up" }),
        )
        .await;
    assert_eq!(status, 200, "{sent}");
    let second = probe.wait_for_spawn_number(&agent_ws, 2).await;
    assert_eq!(second.flag("--resume"), Some(agent_id.as_str()));
    assert_eq!(second.flag("--model"), Some("claude-sonnet-4-6"));
    assert_eq!(second.flag("--effort"), Some("high"));
    assert_eq!(second.flag("--permission-mode"), Some("acceptEdits"));
    probe.wait_for_injection("claude", &agent_id).await;

    // Path B: started via UI `POST /api/sessions/new`, then cold-resumed via
    // flag-less `POST /api/sessions/claude/{id}/message`.
    std::fs::write(ui_ws.join("exit_after_turn"), b"").expect("exit_after_turn");
    let created = probe
        .send_ok(
            "POST",
            "/api/sessions/new",
            json!({
                "source": "claude",
                "cwd": ui_ws.to_string_lossy(),
                "text": "hello ui",
                "model": "claude-opus-4-6",
                "effort": "max",
                "permission": "auto",
            }),
            200,
        )
        .await;
    let ui_id = created["id"].as_str().expect("ui id").to_string();
    let ui_first = probe.wait_for_spawn_number(&ui_ws, 1).await;
    assert_eq!(ui_first.flag("--model"), Some("claude-opus-4-6"));
    assert_eq!(ui_first.flag("--effort"), Some("max"));
    assert_eq!(ui_first.flag("--permission-mode"), Some("auto"));
    probe.seed_session(&probe.managed_root(), &ui_id, &ui_ws);
    wait_resident_gone(&probe, &ui_id).await;

    probe
        .send_ok(
            "POST",
            &format!("/api/sessions/claude/{ui_id}/message"),
            json!({ "text": "resume without flags" }),
            200,
        )
        .await;
    let ui_second = probe.wait_for_spawn_number(&ui_ws, 2).await;
    assert_eq!(ui_second.flag("--resume"), Some(ui_id.as_str()));
    assert_eq!(ui_second.flag("--model"), Some("claude-opus-4-6"));
    assert_eq!(ui_second.flag("--effort"), Some("max"));
    assert_eq!(ui_second.flag("--permission-mode"), Some("auto"));
    probe.wait_for_injection("claude", &ui_id).await;

    // Path C: existing session with no stored prefs receives an explicit
    // `POST /api/sessions/claude/{id}/message` (`deliver_message`) carrying
    // model, effort, and safe permission -> exits -> flag-less cold `--resume`
    // via agent bus restores all three.
    let deliver_id = "eeeeeeee-3333-4333-8333-eeeeeeeeeeee";
    let deliver_ws = own_dir(&probe, "deliver-ws");
    probe.seed_session(&probe.managed_root(), deliver_id, &deliver_ws);
    std::fs::write(deliver_ws.join("exit_after_turn"), b"").expect("exit_after_turn");
    probe
        .send_ok(
            "POST",
            &format!("/api/sessions/claude/{deliver_id}/message"),
            json!({
                "text": "set choices via deliver_message",
                "model": "claude-sonnet-4-6",
                "effort": "medium",
                "permission": "plan",
            }),
            200,
        )
        .await;
    let d_first = probe.wait_for_spawn_number(&deliver_ws, 1).await;
    assert_eq!(d_first.flag("--model"), Some("claude-sonnet-4-6"));
    assert_eq!(d_first.flag("--effort"), Some("medium"));
    assert_eq!(d_first.flag("--permission-mode"), Some("plan"));
    wait_resident_gone(&probe, deliver_id).await;

    let (status, sent) = probe
        .send_as_agent(
            CALLER_ID,
            "POST",
            "/api/agents/send",
            json!({ "target": format!("claude/{deliver_id}"), "message": "cold resume after deliver_message" }),
        )
        .await;
    assert_eq!(status, 200, "{sent}");
    let d_second = probe.wait_for_spawn_number(&deliver_ws, 2).await;
    assert_eq!(d_second.flag("--resume"), Some(deliver_id));
    assert_eq!(d_second.flag("--model"), Some("claude-sonnet-4-6"));
    assert_eq!(d_second.flag("--effort"), Some("medium"));
    assert_eq!(d_second.flag("--permission-mode"), Some("plan"));
    probe.wait_for_injection("claude", deliver_id).await;

    probe.stop().await;
}

/// 2. Switching model mid-session with `/model <id>` persists immediately on
///    clean turn completion so an exit right afterwards cold-resumes on the
///    switched model while keeping original `effort` and `permission`.
#[tokio::test]
async fn in_session_slash_model_persists_across_cold_resume() {
    let probe = Probe::start().await;
    let caller_dir = own_dir(&probe, "caller");
    let ws = own_dir(&probe, "slash-model-ws");
    probe.seed_session(&probe.managed_root(), CALLER_ID, &caller_dir);
    std::fs::write(ws.join("init_model.txt"), "claude-sonnet-4-6\n").expect("init_model");

    let created = probe
        .send_ok(
            "POST",
            "/api/sessions/new",
            json!({
                "source": "claude",
                "cwd": ws.to_string_lossy(),
                "text": "turn one",
                "model": "claude-sonnet-4-6",
                "effort": "high",
                "permission": "auto",
            }),
            200,
        )
        .await;
    let id = created["id"].as_str().expect("id").to_string();
    probe.wait_for_spawn_number(&ws, 1).await;
    probe.seed_session(&probe.managed_root(), &id, &ws);
    probe.wait_for_injection("claude", &id).await;

    // Arm `exit_after_turn` so the resident exits immediately after `/model`
    // completes (before any subsequent turn can emit a fresh `system:init`).
    // Also carry the pre-switch UI dropdown fields (`model: claude-sonnet-4-6`,
    // `effort: high`, `permission: auto`) exactly like the web composer does,
    // verifying `deliver_message` does not race and overwrite the switch back.
    std::fs::write(ws.join("exit_after_turn"), b"").expect("exit_after_turn");
    probe
        .send_ok(
            "POST",
            &format!("/api/sessions/claude/{id}/message"),
            json!({
                "text": "/model claude-haiku-4-5",
                "model": "claude-sonnet-4-6",
                "effort": "high",
                "permission": "auto",
            }),
            200,
        )
        .await;
    wait_resident_gone(&probe, &id).await;

    // Cold resume via agent bus (no flags): must carry the switched model plus
    // original effort and permission.
    let (status, sent) = probe
        .send_as_agent(
            CALLER_ID,
            "POST",
            "/api/agents/send",
            json!({ "target": format!("claude/{id}"), "message": "after slash model" }),
        )
        .await;
    assert_eq!(status, 200, "{sent}");
    let resumed = probe.wait_for_spawn_number(&ws, 2).await;
    assert_eq!(resumed.flag("--resume"), Some(id.as_str()));
    assert_eq!(resumed.flag("--model"), Some("claude-haiku-4-5"));
    assert_eq!(resumed.flag("--effort"), Some("high"));
    assert_eq!(resumed.flag("--permission-mode"), Some("auto"));
    probe.wait_for_injection("claude", &id).await;

    probe.stop().await;
}

/// 3. Creating >300 newer session prefs keeps `GET /api/composer-prefs` capped
///    at 300 while an older existing session still keeps its persisted settings
///    on cold `--resume`.
#[tokio::test]
async fn more_than_300_sessions_does_not_lose_older_session_cold_resume_settings() {
    let probe = Probe::start().await;
    let caller_dir = own_dir(&probe, "caller");
    let old_ws = own_dir(&probe, "old-ws");
    probe.seed_session(&probe.managed_root(), CALLER_ID, &caller_dir);
    probe.seed_session(&probe.managed_root(), OLD_SESSION_ID, &old_ws);

    probe
        .send_ok(
            "PUT",
            &format!("/api/composer-prefs/claude/{OLD_SESSION_ID}"),
            json!({
                "model": "claude-opus-4-6",
                "effort": "high",
                "permission": "auto",
            }),
            200,
        )
        .await;

    // Insert 305 newer session entries into SQLite `scope::COMPOSER` directly
    // (exceeding MAX_SESSION_ENTRIES = 300) without paying 305 HTTP roundtrips.
    {
        let db = droppen_instance::db::at(probe.config_db());
        db.write(|tx| {
            for i in 0..305u32 {
                let key = format!("claude/ffffffff-0000-4000-8000-{i:012}");
                let val = json!({
                    "model": "claude-haiku-4-5",
                    "effort": "low",
                    "permission": "plan",
                    "updatedAt": format!("2099-01-01T00:00:00.{i:04}Z"),
                })
                .to_string();
                tx.execute(
                    "INSERT INTO kv (scope, key, value) VALUES (?1, ?2, ?3)
                     ON CONFLICT(scope, key) DO UPDATE SET value = excluded.value",
                    (droppen_instance::db::scope::COMPOSER, key, val),
                )?;
            }
            Ok(())
        })
        .expect("seed 305 newer prefs");
    }

    // Bulk GET stays bounded at 300.
    let prefs = probe.get_json("/api/composer-prefs").await;
    let count = prefs["sessions"].as_object().expect("sessions map").len();
    assert_eq!(count, 300, "GET /api/composer-prefs stays capped at 300");
    assert!(
        prefs["sessions"].get(&format!("claude/{OLD_SESSION_ID}")).is_none(),
        "oldest entry is outside the 300-item bulk window"
    );

    // Cold resume of the oldest session still restores all three settings!
    let (status, sent) = probe
        .send_as_agent(
            CALLER_ID,
            "POST",
            "/api/agents/send",
            json!({ "target": format!("claude/{OLD_SESSION_ID}"), "message": "wake old session" }),
        )
        .await;
    assert_eq!(status, 200, "{sent}");
    let spawn = probe.wait_for_spawn_number(&old_ws, 1).await;
    assert_eq!(spawn.flag("--resume"), Some(OLD_SESSION_ID));
    assert_eq!(spawn.flag("--model"), Some("claude-opus-4-6"));
    assert_eq!(spawn.flag("--effort"), Some("high"));
    assert_eq!(spawn.flag("--permission-mode"), Some("auto"));
    probe.wait_for_injection("claude", OLD_SESSION_ID).await;

    probe.stop().await;
}

/// 4. `@agentName` addressing works even after the Claude process exits (and
///    its `<pid>.json` vanishes), and when cold `--resume` produces a new
///    derived `<pid>.json` name, the canonical `agentName` stays stable while
///    BOTH the original and newly derived names resolve to the session.
#[tokio::test]
async fn agent_name_addressing_survives_process_exit_and_cold_resume_rotation() {
    let probe = Probe::start().await;
    let caller_dir = own_dir(&probe, "caller");
    let ws = own_dir(&probe, "named-ws");
    probe.seed_session(&probe.managed_root(), CALLER_ID, &caller_dir);

    // Start via UI (`POST /api/sessions/new`) so there is NO `agent-meta` row.
    let created = probe
        .send_ok(
            "POST",
            "/api/sessions/new",
            json!({
                "source": "claude",
                "cwd": ws.to_string_lossy(),
                "text": "hello named",
                "permission": "auto",
            }),
            200,
        )
        .await;
    let id = created["id"].as_str().expect("id").to_string();
    probe.wait_for_spawn_number(&ws, 1).await;
    probe.seed_session(&probe.managed_root(), &id, &ws);
    probe.wait_for_injection("claude", &id).await;

    // Register a real live `<pid>.json` for the spawned fake `claude` process.
    let pid1 = read_pid(&ws);
    let reg1 = write_live_session_reg(&probe.managed_root(), pid1, &id, &ws, "alpha-01");

    let (status, listed) = probe.get_as_agent(CALLER_ID, "/api/agents").await;
    assert_eq!(status, 200, "{listed}");
    let row = listed["agents"]
        .as_array()
        .expect("agents")
        .iter()
        .find(|a| a["id"].as_str() == Some(id.as_str()))
        .expect("session listed");
    assert_eq!(row["agentName"].as_str(), Some("alpha-01"));

    // Terminate process 1 cleanly and remove its `<pid>.json` (simulating CLI exit).
    let _ = std::fs::remove_file(&reg1);
    // SAFETY: `pid1` is our own test fake-claude shell process spawned under `probe`.
    unsafe {
        libc::kill(pid1 as libc::pid_t, libc::SIGTERM);
    }
    wait_resident_gone(&probe, &id).await;

    // Process is gone: `list_agents` still exposes `alpha-01` and `@alpha-01`
    // cold-resumes the session!
    let (status, listed_cold) = probe.get_as_agent(CALLER_ID, "/api/agents").await;
    assert_eq!(status, 200, "{listed_cold}");
    let cold_row = listed_cold["agents"]
        .as_array()
        .expect("agents")
        .iter()
        .find(|a| a["id"].as_str() == Some(id.as_str()))
        .expect("cold session listed");
    assert_eq!(cold_row["agentName"].as_str(), Some("alpha-01"));

    let (status, sent) = probe
        .send_as_agent(
            CALLER_ID,
            "POST",
            "/api/agents/send",
            json!({ "target": "@alpha-01", "message": "wake by @name" }),
        )
        .await;
    assert_eq!(status, 200, "{sent}");
    let spawn2 = probe.wait_for_spawn_number(&ws, 2).await;
    assert_eq!(spawn2.flag("--resume"), Some(id.as_str()));
    assert_eq!(spawn2.flag("--permission-mode"), Some("auto"));
    probe.wait_for_injection("claude", &id).await;

    // Cold-resumed process writes a fresh `<pid2>.json` with a new derived name.
    let pid2 = read_pid(&ws);
    assert_ne!(pid1, pid2, "cold resume spawned a new process");
    let _reg2 = write_live_session_reg(&probe.managed_root(), pid2, &id, &ws, "alpha-99");

    // Canonical `agentName` remains `alpha-01` AND both `@alpha-01` and
    // `@alpha-99` resolve to `claude/{id}`.
    let (status, listed_resumed) = probe.get_as_agent(CALLER_ID, "/api/agents").await;
    assert_eq!(status, 200, "{listed_resumed}");
    let resumed_row = listed_resumed["agents"]
        .as_array()
        .expect("agents")
        .iter()
        .find(|a| a["id"].as_str() == Some(id.as_str()))
        .expect("resumed session listed");
    assert_eq!(
        resumed_row["agentName"].as_str(),
        Some("alpha-01"),
        "canonical agentName must stay stable after cold resume"
    );

    for target in ["@alpha-01", "@alpha-99"] {
        let (status, resp) = probe
            .get_as_agent(CALLER_ID, &format!("/api/agents/transcript?target={target}"))
            .await;
        assert_eq!(status, 200, "{target}: {resp}");
        assert_eq!(resp["id"].as_str(), Some(id.as_str()));
        assert_eq!(resp["agentName"].as_str(), Some("alpha-01"));
    }

    probe.stop().await;
}

/// 5. Real standalone `droppen-server` binary + real `session-shim` + real
///    100ms status poller: a watched worker whose CLI completes its turn
///    cleanly and exits IMMEDIATELY produces `turn_end` and ZERO spurious
///    `exit` receipts.
#[tokio::test]
async fn real_server_fast_post_turn_exit_emits_only_turn_end_and_no_exit_receipt() {
    let home = tempfile::tempdir().expect("tempdir");
    // Bootstrap instance layout and seed the leader session using `Probe::start_at`,
    // then stop the in-process probe and launch the real `droppen-server` binary.
    let probe = Probe::start_at(home.path()).await;
    let leader_dir = own_dir(&probe, "leader");
    let worker_ws = probe.workspace();
    let managed = probe.managed_root();
    probe.seed_session(&managed, CALLER_ID, &leader_dir);
    let secret = probe.bus_secret().await;
    probe.stop().await;

    let token = droppen_drive::agents::mint_token_with_secret(
        &secret,
        DEFAULT_INSTANCE,
        droppen_sessions::Source::Claude,
        CALLER_ID,
    );

    // Hold the worker's turn while the 100ms status poller observes it busy,
    // then have it emit `result: success` and immediately `exit 0`.
    plan_held_cli(&worker_ws);
    std::fs::write(worker_ws.join("exit_after_turn"), b"").expect("exit_after_turn");

    let server = common::spawn_server(
        home.path(),
        DEFAULT_INSTANCE,
        &[("DROPPEN_AGENT_STATUS_POLL_MS", "100")],
    )
    .await;

    let body = json!({
        "cwd": worker_ws.to_string_lossy(),
        "initialPrompt": "do work and exit cleanly",
        "model": "claude-sonnet-4-6",
        "effort": "high",
        "permission": "auto",
    })
    .to_string();
    let (status, raw) = http_agent_post(server.addr, "/api/agents/sessions", &token, &body).await;
    assert_eq!(status, 200, "start worker: {raw}");
    let started: Value = serde_json::from_str(&raw).expect("start json");
    let worker_id = started["id"].as_str().expect("worker id").to_string();

    // Seed assistant transcript so `turn_end` carries `<last-line>`.
    common::seed_transcript(
        &managed,
        "-workspace",
        &worker_id,
        &[
            json!({
                "type": "user",
                "cwd": worker_ws.to_string_lossy(),
                "timestamp": "2026-12-03T10:00:00.000Z",
                "message": {"content": [{"type": "text", "text": "do work and exit cleanly"}]},
            }),
            json!({
                "type": "assistant",
                "cwd": worker_ws.to_string_lossy(),
                "timestamp": "2026-12-03T10:00:05.000Z",
                "message": {"role": "assistant", "content": [{"type": "text", "text": "completed cleanly"}]},
            }),
        ],
    );

    // First ensure the fake CLI has actually booted through `session-shim` and
    // is held mid-turn, then wait several 100ms status poll cycles so the
    // poller observes the worker busy (`tracker.alive[worker] = true`) before
    // releasing it to emit `result: success` and `exit 0` immediately.
    common::wait_for("first held worker spawn", Duration::from_secs(20), || {
        support::Spawn::read(&worker_ws).is_some()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(350)).await;
    release_turn(&worker_ws);

    let receipts = wait_for_prompts(&leader_dir, 1).await;
    assert!(
        receipts[0].contains(&format!(" event=\"turn_end\" subject=\"claude/{worker_id}\"")),
        "expected turn_end receipt: {}",
        receipts[0]
    );

    // Wait across several more 100ms status poll cycles to prove no spurious
    // `exit` receipt fires after the resident vanished cleanly.
    tokio::time::sleep(Duration::from_millis(700)).await;
    let all_receipts = prompts(&leader_dir);
    assert_eq!(
        all_receipts.len(),
        1,
        "must emit only turn_end and zero spurious exit receipts: {all_receipts:#?}"
    );
    assert!(
        all_receipts.iter().all(|r| !r.contains(" event=\"exit\" ")),
        "spurious exit receipt emitted: {all_receipts:#?}"
    );

    // Bonus: cold-resume the exited worker on the real server and verify all
    // three settings survive across the real server + real session-shim.
    let send_body = json!({
        "target": format!("claude/{worker_id}"),
        "message": "cold resume on real server",
    })
    .to_string();
    let (status, raw) = http_agent_post(server.addr, "/api/agents/send", &token, &send_body).await;
    assert_eq!(status, 200, "cold resume send: {raw}");
    common::wait_for("second spawn on real server", Duration::from_secs(20), || {
        support::call_count(&worker_ws) >= 2 && support::Spawn::read(&worker_ws).is_some()
    })
    .await;
    let resumed = support::Spawn::read(&worker_ws).expect("second spawn");
    assert_eq!(resumed.flag("--resume"), Some(worker_id.as_str()));
    assert_eq!(resumed.flag("--model"), Some("claude-sonnet-4-6"));
    assert_eq!(resumed.flag("--effort"), Some("high"));
    assert_eq!(resumed.flag("--permission-mode"), Some("auto"));

    server.kill();
}

async fn http_agent_post(addr: std::net::SocketAddr, path: &str, token: &str, body: &str) -> (u16, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(addr).await.expect("connect server");
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).await.expect("write request");
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.expect("read response");
    let raw = String::from_utf8_lossy(&buf);
    let (head, body) = raw.split_once("\r\n\r\n").expect("http split");
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .expect("http status");
    (status, body.to_string())
}
