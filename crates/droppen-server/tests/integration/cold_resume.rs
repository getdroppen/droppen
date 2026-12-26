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

    // Path D (L10): `POST /api/chats/new` persists `model` and `effort`
    // without storing a permission mode; cold `--resume` restores both and
    // never adds `--permission-mode`.
    let chats_dir = probe.home.join(".local/share/remote-hand/chats");
    std::fs::create_dir_all(&chats_dir).expect("chats dir");
    std::fs::write(chats_dir.join("exit_after_turn"), b"").expect("chat exit_after_turn");
    let chat_created = probe
        .send_ok(
            "POST",
            "/api/chats/new",
            json!({
                "backend": "claude",
                "text": "hello chat",
                "model": "claude-haiku-4-5",
                "effort": "low",
            }),
            200,
        )
        .await;
    let chat_id = chat_created["id"].as_str().expect("chat id").to_string();
    let chat_first = probe.wait_for_spawn_number(&chats_dir, 1).await;
    assert_eq!(chat_first.flag("--model"), Some("claude-haiku-4-5"));
    assert_eq!(chat_first.flag("--effort"), Some("low"));
    assert_eq!(chat_first.flag("--permission-mode"), None);
    probe.seed_session(&probe.managed_root(), &chat_id, &chats_dir);
    wait_resident_gone(&probe, &chat_id).await;

    let chat_pref = probe.get_json(&format!("/api/composer-prefs/claude/{chat_id}")).await;
    assert_eq!(chat_pref["model"].as_str(), Some("claude-haiku-4-5"));
    assert_eq!(chat_pref["effort"].as_str(), Some("low"));
    assert!(chat_pref.get("permission").is_none(), "chats must never persist permission: {chat_pref}");

    probe
        .send_ok(
            "POST",
            &format!("/api/sessions/claude/{chat_id}/message"),
            json!({ "text": "follow up chat without flags" }),
            200,
        )
        .await;
    let chat_second = probe.wait_for_spawn_number(&chats_dir, 2).await;
    assert_eq!(chat_second.flag("--resume"), Some(chat_id.as_str()));
    assert_eq!(chat_second.flag("--model"), Some("claude-haiku-4-5"));
    assert_eq!(chat_second.flag("--effort"), Some("low"));
    assert_eq!(chat_second.flag("--permission-mode"), None, "chat cold resume must not pass --permission-mode");
    probe.wait_for_injection("claude", &chat_id).await;

    probe.stop().await;
}

/// 2. Switching model mid-session with `/model <id>` requires CLI confirmation
///    (`"Set model to …"`): a rejected `/model` (`is_error: false`,
///    `"Model '...' not found"`) must NOT persist, whereas a confirmed switch
///    persists immediately so an exit right afterwards cold-resumes on the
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

    // 2a. Rejected `/model nonexistent-xyz` returns `subtype: "success", is_error: false`
    //     with `"Model 'nonexistent-xyz' not found"` (matching real Claude 2.1.312):
    //     must NOT overwrite the persisted model.
    std::fs::write(ws.join("result_text.txt"), "Model 'nonexistent-xyz' not found").expect("reject text");
    probe
        .send_ok(
            "POST",
            &format!("/api/sessions/claude/{id}/message"),
            json!({
                "text": "/model nonexistent-xyz",
                "model": "claude-sonnet-4-6",
                "effort": "high",
                "permission": "auto",
            }),
            200,
        )
        .await;
    probe.wait_for_injection("claude", &id).await;
    let after_reject = probe.get_json(&format!("/api/composer-prefs/claude/{id}")).await;
    assert_eq!(
        after_reject["model"].as_str(),
        Some("claude-sonnet-4-6"),
        "rejected /model must not overwrite stored model: {after_reject}"
    );

    // 2b. Confirmed `/model claude-haiku-4-5` returns `"Set model to `Haiku 4.5`
    //     for this session only"` (matching real Claude 2.1.312) and immediately
    //     exits (`exit_after_turn`). Also carry pre-switch UI dropdown fields
    //     to verify `deliver_message` does not race and clobber the switch.
    std::fs::write(
        ws.join("result_text.txt"),
        "Set model to `Haiku 4.5` for this session only",
    )
    .expect("confirm text");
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
        prefs["sessions"].get(format!("claude/{OLD_SESSION_ID}")).is_none(),
        "oldest entry is outside the 300-item bulk window"
    );

    // M3: Single-session GET still returns the older session's exact choice so
    // the web composer never falls back to defaults and clobbers server state.
    let single = probe.get_json(&format!("/api/composer-prefs/claude/{OLD_SESSION_ID}")).await;
    assert_eq!(single["model"].as_str(), Some("claude-opus-4-6"));
    assert_eq!(single["effort"].as_str(), Some("high"));
    assert_eq!(single["permission"].as_str(), Some("auto"));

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

/// 4. `@agentName` addressing across exit, cold resume, real `<dir>-<2hex>`
///    collisions (H1), and spoofed `<pid>.json` registrations (M5).
#[tokio::test]
async fn agent_name_addressing_survives_process_exit_and_cold_resume_rotation() {
    let probe = Probe::start().await;
    let caller_dir = own_dir(&probe, "caller");
    let ws = own_dir(&probe, "named-ws");
    let ws2 = own_dir(&probe, "named-ws-2");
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

    // M5: A spoofed `<pid>.json` written by an unrelated live process (this
    // test process's PID, NOT matching `runs.cli_pid`) claiming another owned
    // session must be ignored and NEVER persisted.
    let victim_id = "dddddddd-7777-4777-8777-dddddddddddd";
    let victim_ws = own_dir(&probe, "victim-ws");
    probe.seed_session(&probe.managed_root(), victim_id, &victim_ws);
    let spoof_reg = write_live_session_reg(
        &probe.managed_root(),
        std::process::id(),
        victim_id,
        &victim_ws,
        "spoof-9a",
    );
    let (status, listed_spoof) = probe.get_as_agent(CALLER_ID, "/api/agents").await;
    assert_eq!(status, 200, "{listed_spoof}");
    let victim_row = listed_spoof["agents"]
        .as_array()
        .expect("agents")
        .iter()
        .find(|a| a["id"].as_str() == Some(victim_id))
        .expect("victim listed");
    assert_eq!(
        victim_row["agentName"].as_str(),
        None,
        "unverified <pid>.json must not claim an owned session's agentName: {victim_row}"
    );
    let (spoof_status, _) = probe
        .get_as_agent(CALLER_ID, "/api/agents/transcript?target=@spoof-9a")
        .await;
    assert_eq!(spoof_status, 404, "spoofed @name must not resolve");
    let _ = std::fs::remove_file(&spoof_reg);

    // Register a real live `<pid>.json` for the Droppen-spawned fake `claude`
    // process (matching `runs.cli_pid` and start token) using realistic `<dir>-<2hex>`.
    let pid1 = read_pid(&ws);
    let reg1 = write_live_session_reg(&probe.managed_root(), pid1, &id, &ws, "droppen-2b");

    let (status, listed) = probe.get_as_agent(CALLER_ID, "/api/agents").await;
    assert_eq!(status, 200, "{listed}");
    let row = listed["agents"]
        .as_array()
        .expect("agents")
        .iter()
        .find(|a| a["id"].as_str() == Some(id.as_str()))
        .expect("session listed");
    assert_eq!(row["agentName"].as_str(), Some("droppen-2b"));

    // Terminate process 1 cleanly and remove its `<pid>.json` (simulating CLI exit).
    let _ = std::fs::remove_file(&reg1);
    // SAFETY: `pid1` is our own test fake-claude shell process spawned under `probe`.
    unsafe {
        libc::kill(pid1 as libc::pid_t, libc::SIGTERM);
    }
    wait_resident_gone(&probe, &id).await;

    // Process is gone: `list_agents` still exposes `droppen-2b` and `@droppen-2b`
    // cold-resumes the session!
    let (status, listed_cold) = probe.get_as_agent(CALLER_ID, "/api/agents").await;
    assert_eq!(status, 200, "{listed_cold}");
    let cold_row = listed_cold["agents"]
        .as_array()
        .expect("agents")
        .iter()
        .find(|a| a["id"].as_str() == Some(id.as_str()))
        .expect("cold session listed");
    assert_eq!(cold_row["agentName"].as_str(), Some("droppen-2b"));

    let (status, sent) = probe
        .send_as_agent(
            CALLER_ID,
            "POST",
            "/api/agents/send",
            json!({ "target": "@droppen-2b", "message": "wake by @name" }),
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
    let reg2 = write_live_session_reg(&probe.managed_root(), pid2, &id, &ws, "droppen-86");

    // Canonical `agentName` remains `droppen-2b` AND while alive both
    // `@droppen-2b` (stable) and `@droppen-86` (live) resolve to `claude/{id}`.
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
        Some("droppen-2b"),
        "canonical agentName must stay stable after cold resume"
    );

    for target in ["@droppen-2b", "@droppen-86"] {
        let (status, resp) = probe
            .get_as_agent(CALLER_ID, &format!("/api/agents/transcript?target={target}"))
            .await;
        assert_eq!(status, 200, "{target}: {resp}");
        assert_eq!(resp["id"].as_str(), Some(id.as_str()));
        assert_eq!(resp["agentName"].as_str(), Some("droppen-2b"));
    }

    // Stop process 2 so `id` is offline again (`droppen-86` must NOT be hoarded).
    let _ = std::fs::remove_file(&reg2);
    // SAFETY: `pid2` is our own test fake-claude shell process spawned under `probe`.
    unsafe {
        libc::kill(pid2 as libc::pid_t, libc::SIGTERM);
    }
    wait_resident_gone(&probe, &id).await;
    let (gone_status, _) = probe
        .get_as_agent(CALLER_ID, "/api/agents/transcript?target=@droppen-86")
        .await;
    assert_eq!(gone_status, 404, "historical post-resume live name must not persist after exit");

    // N1 canonical-first collision & hijack resistance: a second live session
    // starts and draws the same `<dir>-<2hex>` derived name `droppen-2b` while
    // `id` is offline. Canonical owner `id` MUST STILL win (`@droppen-2b` -> `id`),
    // while `id2` receives a unique disambiguated canonical name (`droppen-2b-<id4>`)
    // so it is addressable without hijacking `id`.
    let created2 = probe
        .send_ok(
            "POST",
            "/api/sessions/new",
            json!({
                "source": "claude",
                "cwd": ws2.to_string_lossy(),
                "text": "colliding derived name",
                "permission": "auto",
            }),
            200,
        )
        .await;
    let id2 = created2["id"].as_str().expect("id2").to_string();
    probe.wait_for_spawn_number(&ws2, 1).await;
    probe.seed_session(&probe.managed_root(), &id2, &ws2);
    probe.wait_for_injection("claude", &id2).await;
    let pid3 = read_pid(&ws2);
    let reg3 = write_live_session_reg(&probe.managed_root(), pid3, &id2, &ws2, "droppen-2b");

    let (status, canonical_hit) = probe
        .get_as_agent(CALLER_ID, "/api/agents/transcript?target=@droppen-2b")
        .await;
    assert_eq!(status, 200, "canonical owner must win over colliding live derived name: {canonical_hit}");
    assert_eq!(
        canonical_hit["id"].as_str(),
        Some(id.as_str()),
        "colliding live session must never hijack @droppen-2b from offline canonical owner"
    );
    let (list_status, listed) = probe.get_as_agent(CALLER_ID, "/api/agents").await;
    assert_eq!(list_status, 200, "{listed}");
    let id2_canonical = listed["agents"]
        .as_array()
        .expect("agents array")
        .iter()
        .find(|a| a["id"].as_str() == Some(id2.as_str()))
        .and_then(|a| a["agentName"].as_str())
        .expect("id2 canonical name")
        .to_string();
    assert!(
        id2_canonical.starts_with("droppen-2b-") && id2_canonical != "droppen-2b",
        "colliding second session gets disambiguated canonical name: {id2_canonical}"
    );
    let (live2_status, live2_hit) = probe
        .get_as_agent(CALLER_ID, &format!("/api/agents/transcript?target=@{id2_canonical}"))
        .await;
    assert_eq!(live2_status, 200, "{live2_hit}");
    assert_eq!(live2_hit["id"].as_str(), Some(id2.as_str()));

    // Once `id2` exits, both sessions remain addressable by their distinct canonical names.
    let _ = std::fs::remove_file(&reg3);
    // SAFETY: `pid3` is our own test fake-claude shell process spawned under `probe`.
    unsafe {
        libc::kill(pid3 as libc::pid_t, libc::SIGTERM);
    }
    wait_resident_gone(&probe, &id2).await;

    let (s1_status, s1_resp) = probe
        .get_as_agent(CALLER_ID, "/api/agents/transcript?target=@droppen-2b")
        .await;
    assert_eq!(s1_status, 200, "{s1_resp}");
    assert_eq!(s1_resp["id"].as_str(), Some(id.as_str()));
    let (s2_status, s2_resp) = probe
        .get_as_agent(CALLER_ID, &format!("/api/agents/transcript?target=@{id2_canonical}"))
        .await;
    assert_eq!(s2_status, 200, "{s2_resp}");
    assert_eq!(s2_resp["id"].as_str(), Some(id2.as_str()));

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

    server.kill().await;
}

/// 6. M1 upgrade backfill:
///    - A pre-upgrade session whose resident is live (no `composer_prefs` row)
///      backfills its `model`, `effort`, and safe `permission` from its live
///      `Fingerprint` when a turn finishes, so cold `--resume` reproduces them.
///    - An offline pre-upgrade session with no `composer_prefs` row backfills
///      `model` from its transcript's last assistant message without storing any
///      dangerous permission.
#[tokio::test]
async fn legacy_sessions_backfill_settings_from_live_fingerprint_and_transcript() {
    let probe = Probe::start().await;
    let caller_dir = own_dir(&probe, "caller");
    let live_ws = own_dir(&probe, "legacy-live-ws");
    let offline_ws = own_dir(&probe, "legacy-offline-ws");
    probe.seed_session(&probe.managed_root(), CALLER_ID, &caller_dir);

    // 6a. Live pre-upgrade session: start with opus/high/acceptEdits, then
    //     delete its `composer_prefs` row (simulating pre-upgrade DB state
    //     where only the live resident's `Fingerprint` held model/effort).
    let created = probe
        .send_ok(
            "POST",
            "/api/sessions/new",
            json!({
                "source": "claude",
                "cwd": live_ws.to_string_lossy(),
                "text": "initial legacy turn",
                "model": "claude-opus-4-6",
                "effort": "high",
                "permission": "acceptEdits",
            }),
            200,
        )
        .await;
    let live_id = created["id"].as_str().expect("live id").to_string();
    probe.wait_for_spawn_number(&live_ws, 1).await;
    probe.seed_session(&probe.managed_root(), &live_id, &live_ws);
    probe.wait_for_injection("claude", &live_id).await;

    // Delete the `composer_prefs` row to simulate pre-upgrade state.
    droppen_instance::db::at(probe.config_db()).kv_remove(
        droppen_instance::db::scope::COMPOSER,
        &format!("claude/{live_id}"),
    );
    let empty = probe.get_json(&format!("/api/composer-prefs/claude/{live_id}")).await;
    assert!(empty.get("model").is_none(), "pre-upgrade row cleared: {empty}");

    // Run one flag-less bus turn and exit cleanly -> live fingerprint backfills
    // `model`, `effort`, and safe `permission`.
    std::fs::write(live_ws.join("exit_after_turn"), b"").expect("exit_after_turn");
    let (status, sent) = probe
        .send_as_agent(
            CALLER_ID,
            "POST",
            "/api/agents/send",
            json!({ "target": format!("claude/{live_id}"), "message": "turn while live" }),
        )
        .await;
    assert_eq!(status, 200, "{sent}");
    wait_resident_gone(&probe, &live_id).await;

    let backfilled = probe.get_json(&format!("/api/composer-prefs/claude/{live_id}")).await;
    assert_eq!(backfilled["model"].as_str(), Some("claude-opus-4-6"));
    assert_eq!(backfilled["effort"].as_str(), Some("high"));
    assert_eq!(backfilled["permission"].as_str(), Some("acceptEdits"));

    // Cold resume via flag-less bus message now preserves all three!
    let (status, sent2) = probe
        .send_as_agent(
            CALLER_ID,
            "POST",
            "/api/agents/send",
            json!({ "target": format!("claude/{live_id}"), "message": "cold resume after backfill" }),
        )
        .await;
    assert_eq!(status, 200, "{sent2}");
    let resumed = probe.wait_for_spawn_number(&live_ws, 2).await;
    assert_eq!(resumed.flag("--resume"), Some(live_id.as_str()));
    assert_eq!(resumed.flag("--model"), Some("claude-opus-4-6"));
    assert_eq!(resumed.flag("--effort"), Some("high"));
    assert_eq!(resumed.flag("--permission-mode"), Some("acceptEdits"));
    probe.wait_for_injection("claude", &live_id).await;

    // 6b. N4: A session launched WITHOUT an explicit `--model` (relying on its
    //     account's `ANTHROPIC_MODEL` or CLI default) must NOT pin the
    //     resolved/transcript model into `composer_prefs`, so subsequent cold
    //     resume (including after account rotation) omits `--model`.
    let default_ws = own_dir(&probe, "legacy-default-ws");
    std::fs::write(default_ws.join("exit_after_turn"), b"").expect("exit_after_turn");
    let created_default = probe
        .send_ok(
            "POST",
            "/api/sessions/new",
            json!({
                "source": "claude",
                "cwd": default_ws.to_string_lossy(),
                "text": "account default turn",
                "permission": "auto",
            }),
            200,
        )
        .await;
    let default_id = created_default["id"].as_str().expect("default id").to_string();
    probe.wait_for_spawn_number(&default_ws, 1).await;
    probe.seed_session(&probe.managed_root(), &default_id, &default_ws);
    wait_resident_gone(&probe, &default_id).await;

    let default_prefs = probe.get_json(&format!("/api/composer-prefs/claude/{default_id}")).await;
    assert!(
        default_prefs.get("model").is_none(),
        "default/resolved model must never be pinned as explicit pick: {default_prefs}"
    );
    let (status, sent_def) = probe
        .send_as_agent(
            CALLER_ID,
            "POST",
            "/api/agents/send",
            json!({ "target": format!("claude/{default_id}"), "message": "cold resume after rotation" }),
        )
        .await;
    assert_eq!(status, 200, "{sent_def}");
    let resumed_default = probe.wait_for_spawn_number(&default_ws, 2).await;
    assert_eq!(resumed_default.flag("--resume"), Some(default_id.as_str()));
    assert_eq!(
        resumed_default.flag("--model"),
        None,
        "cold resume of account-default session must omit --model so rotated account's model applies"
    );
    assert_eq!(resumed_default.flag("--permission-mode"), Some("auto"));
    probe.wait_for_injection("claude", &default_id).await;

    // 6c. N4 offline transcript backfill: an offline pre-upgrade session with
    //     NO `composer_prefs` row whose transcript records `permissionMode: "acceptEdits"`
    //     and assistant `message.model: "claude-sonnet-4-6"` backfills ONLY the
    //     safe `permission` and NEVER pins the transcript's resolved `model`.
    let offline_id = "cccccccc-8888-4888-8888-cccccccccccc";
    common::seed_transcript(
        &probe.managed_root(),
        "-legacy-offline-ws",
        offline_id,
        &[
            json!({
                "type": "user",
                "cwd": offline_ws.to_string_lossy(),
                "permissionMode": "acceptEdits",
                "timestamp": "2026-12-03T10:00:00.000Z",
                "message": {"role": "user", "content": "hi"},
            }),
            json!({
                "type": "assistant",
                "cwd": offline_ws.to_string_lossy(),
                "timestamp": "2026-12-03T10:00:05.000Z",
                "message": {
                    "role": "assistant",
                    "model": "claude-sonnet-4-6",
                    "content": [{"type": "text", "text": "hello"}],
                },
            }),
        ],
    );
    let (status, sent_off) = probe
        .send_as_agent(
            CALLER_ID,
            "POST",
            "/api/agents/send",
            json!({ "target": format!("claude/{offline_id}"), "message": "wake offline legacy" }),
        )
        .await;
    assert_eq!(status, 200, "{sent_off}");
    let offline_spawn = probe.wait_for_spawn_number(&offline_ws, 1).await;
    assert_eq!(offline_spawn.flag("--resume"), Some(offline_id));
    assert_eq!(
        offline_spawn.flag("--model"),
        None,
        "transcript-observed model must NOT be pinned as an explicit --model pick"
    );
    assert_eq!(
        offline_spawn.flag("--permission-mode"),
        Some("acceptEdits"),
        "safe permissionMode from transcript still backfills"
    );
    probe.wait_for_injection("claude", offline_id).await;

    probe.stop().await;
}

/// 7. L10 scheduled task cold-resume E2E + M4 boot orphan pruning on a real
///    standalone `droppen-server` binary.
#[tokio::test]
async fn real_server_schedule_cold_resume_and_boot_orphan_pruning() {
    let home = tempfile::tempdir().expect("tempdir");
    let probe = Probe::start_at(home.path()).await;
    let caller_dir = own_dir(&probe, "caller");
    let sched_ws = own_dir(&probe, "sched-ws");
    let kept_ws = own_dir(&probe, "kept-ws");
    let managed = probe.managed_root();
    probe.seed_session(&managed, CALLER_ID, &caller_dir);
    probe.seed_session(&managed, OLD_SESSION_ID, &kept_ws);

    // Seed `defaults`, a real existing owned session, an owned orphan session
    // (transcript deleted from disk), AND a foreign/sibling session in shared
    // `config_db` (NOT in this instance's `owned_sessions`), plus a sibling
    // instance `state.db` sentinel that must never be opened or migrated (N2/N3).
    let orphan_id = "deadbeef-0000-4000-8000-000000000000";
    let archived_gone_id = "deadbeef-0000-4000-8000-000000000003";
    let archived_kept_id = "deadbeef-0000-4000-8000-000000000004";
    let unparseable_id = "badc0ffe-0000-4000-8000-000000000002";
    let sibling_sess_id = "facefeed-0000-4000-8000-000000000001";
    // Unparseable transcript file exists on disk: `list()` skips it, but
    // `transcript_disk_presence()` confirms it exists so boot pruning preserves its rows.
    let bad_proj = managed.join("projects").join("-bad-ws");
    std::fs::create_dir_all(&bad_proj).expect("bad proj dir");
    std::fs::write(bad_proj.join(format!("{unparseable_id}.jsonl")), b"{not valid json\n").expect("corrupt jsonl");
    // Archived session with transcript STILL on disk vs archived session whose
    // transcript file was deleted (R4).
    probe.seed_session(&managed, archived_kept_id, &kept_ws);

    let config_db = droppen_instance::db::at(probe.config_db());
    config_db.kv_set(
        droppen_instance::db::scope::COMPOSER,
        "defaults",
        &json!({ "claude": { "model": "opus", "updatedAt": "2026-12-03T00:00:00.000Z" } }).to_string(),
    );
    config_db.kv_set(
        droppen_instance::db::scope::COMPOSER,
        &format!("claude/{OLD_SESSION_ID}"),
        &json!({ "model": "claude-opus-4-6", "effort": "high", "permission": "auto", "updatedAt": "2026-12-03T00:00:00.000Z" }).to_string(),
    );
    config_db.kv_set(
        droppen_instance::db::scope::COMPOSER,
        &format!("claude/{orphan_id}"),
        &json!({ "model": "haiku", "updatedAt": "2026-12-03T00:00:00.000Z" }).to_string(),
    );
    config_db.kv_set(
        droppen_instance::db::scope::COMPOSER,
        &format!("claude/{archived_gone_id}"),
        &json!({ "model": "haiku", "updatedAt": "2026-12-03T00:00:00.000Z" }).to_string(),
    );
    config_db.kv_set(
        droppen_instance::db::scope::COMPOSER,
        &format!("claude/{archived_kept_id}"),
        &json!({ "model": "claude-opus-4-6", "updatedAt": "2026-12-03T00:00:00.000Z" }).to_string(),
    );
    config_db.kv_set(
        droppen_instance::db::scope::COMPOSER,
        &format!("claude/{unparseable_id}"),
        &json!({ "model": "claude-opus-4-6", "updatedAt": "2026-12-03T00:00:00.000Z" }).to_string(),
    );
    config_db.kv_set(
        droppen_instance::db::scope::COMPOSER,
        &format!("claude/{sibling_sess_id}"),
        &json!({ "model": "claude-opus-4-6", "updatedAt": "2026-12-03T00:00:00.000Z" }).to_string(),
    );
    let instance_db_path = home
        .path()
        .join(".local/share/remote-hand/instances")
        .join(DEFAULT_INSTANCE)
        .join("state.db");
    let sibling_dir = home.path().join(".local/share/remote-hand/instances/sibling");
    std::fs::create_dir_all(&sibling_dir).expect("sibling dir");
    let sibling_db = sibling_dir.join("state.db");
    let sibling_sentinel = b"unopened-sibling-db-sentinel";
    std::fs::write(&sibling_db, sibling_sentinel).expect("sibling db");

    let paths = droppen_instance::paths::Paths::for_instance(home.path().to_path_buf(), DEFAULT_INSTANCE);
    droppen_provider_claude_code::sessions::claude::archive::archive_claude_session(&paths, archived_gone_id)
        .await
        .expect("archive gone");
    droppen_provider_claude_code::sessions::claude::archive::archive_claude_session(&paths, archived_kept_id)
        .await
        .expect("archive kept");
    for owned_id in [OLD_SESSION_ID, orphan_id, archived_gone_id, archived_kept_id, unparseable_id] {
        droppen_sessions::owned_sessions::record_as(&paths, droppen_sessions::Source::Claude, owned_id)
            .await
            .expect("own");
    }
    droppen_sessions::agent_names::observe(&paths, droppen_sessions::Source::Claude, OLD_SESSION_ID, "kept-1a");
    droppen_sessions::agent_names::observe(&paths, droppen_sessions::Source::Claude, orphan_id, "orphan-9f");
    droppen_sessions::agent_names::observe(&paths, droppen_sessions::Source::Claude, archived_gone_id, "arch-01");
    droppen_sessions::agent_names::observe(&paths, droppen_sessions::Source::Claude, archived_kept_id, "arch-02");
    droppen_sessions::agent_names::observe(&paths, droppen_sessions::Source::Claude, unparseable_id, "bad-7c");

    let secret = probe.bus_secret().await;
    probe.stop().await;

    // Boot real standalone `droppen-server`: background boot orphan pruning
    // must drop owned `orphan_id` AND `archived_gone_id` (R4) from BOTH tables
    // while keeping `OLD_SESSION_ID`, `archived_kept_id`, `unparseable_id`,
    // `defaults`, sibling's `composer` row, and leaving sibling's `state.db` untouched.
    let server = common::spawn_server(home.path(), DEFAULT_INSTANCE, &[]).await;
    common::wait_for("boot orphan pruning to finish", Duration::from_secs(15), || {
        let cfg = droppen_instance::db::at(paths.config_db());
        let inst = droppen_instance::db::at(paths.instance_db());
        cfg.kv_get(droppen_instance::db::scope::COMPOSER, &format!("claude/{orphan_id}")).is_none()
            && cfg
                .kv_get(droppen_instance::db::scope::COMPOSER, &format!("claude/{archived_gone_id}"))
                .is_none()
            && inst
                .kv_get(
                    droppen_instance::db::scope::SESSION_AGENT_NAMES,
                    &format!("claude/{orphan_id}"),
                )
                .is_none()
            && inst
                .kv_get(
                    droppen_instance::db::scope::SESSION_AGENT_NAMES,
                    &format!("claude/{archived_gone_id}"),
                )
                .is_none()
    })
    .await;
    let cfg = droppen_instance::db::at(paths.config_db());
    assert!(
        cfg.kv_get(droppen_instance::db::scope::COMPOSER, "defaults").is_some(),
        "source defaults must survive boot orphan prune"
    );
    assert!(
        cfg.kv_get(droppen_instance::db::scope::COMPOSER, &format!("claude/{OLD_SESSION_ID}")).is_some(),
        "existing session's composer row must survive boot orphan prune"
    );
    assert!(
        cfg.kv_get(droppen_instance::db::scope::COMPOSER, &format!("claude/{archived_kept_id}")).is_some(),
        "archived session whose transcript still exists on disk must survive boot orphan prune"
    );
    assert!(
        droppen_sessions::agent_names::get(&paths, droppen_sessions::Source::Claude, archived_kept_id).is_some(),
        "archived session with transcript on disk keeps its agent name"
    );
    assert!(
        cfg.kv_get(droppen_instance::db::scope::COMPOSER, &format!("claude/{unparseable_id}")).is_some(),
        "unparseable transcript that still exists on disk must NOT be pruned"
    );
    assert!(
        droppen_sessions::agent_names::get(&paths, droppen_sessions::Source::Claude, unparseable_id).is_some(),
        "unparseable transcript's agent name must NOT be pruned"
    );
    assert!(
        cfg.kv_get(droppen_instance::db::scope::COMPOSER, &format!("claude/{sibling_sess_id}")).is_some(),
        "sibling/foreign instance's composer row must never be deleted"
    );
    assert_eq!(
        std::fs::read(&sibling_db).expect("sibling db"),
        sibling_sentinel,
        "sibling instance state.db must never be opened, migrated, or set aside"
    );
    assert!(
        droppen_sessions::agent_names::get(&paths, droppen_sessions::Source::Claude, OLD_SESSION_ID).is_some(),
        "existing session's agent name must survive boot orphan prune"
    );

    // L10: Create a scheduled task with explicit model/effort/permission, bring
    // it due, let its first turn finish and exit cleanly, then cold-resume via
    // agent bus and verify all three settings survive.
    std::fs::write(sched_ws.join("exit_after_turn"), b"").expect("exit_after_turn");
    let create_body = json!({
        "name": "cold-resume-sched",
        "source": "claude",
        "expr": "* * * * *",
        "cwd": sched_ws.to_string_lossy(),
        "prompt": "scheduled tick",
        "model": "claude-opus-4-6",
        "effort": "high",
        "permission": "auto",
    })
    .to_string();
    let (status, raw) = http_plain_post(server.addr, "/api/scheduled-tasks", &create_body).await;
    assert_eq!(status, 200, "create scheduled task: {raw}");

    // Bring the next run into the past so the runner fires immediately.
    {
        let conn = rusqlite::Connection::open(&instance_db_path).expect("open instance db");
        let due = std::time::SystemTime::now() - Duration::from_secs(1);
        let due_ms = due.duration_since(std::time::UNIX_EPOCH).expect("after the epoch").as_millis() as i64;
        let brought = conn
            .execute("UPDATE schedules SET next_run_ms = ?1 WHERE state = 'active'", [due_ms])
            .expect("update next_run_ms");
        assert!(brought > 0);
    }

    common::wait_for("scheduled task first spawn", Duration::from_secs(20), || {
        support::call_count(&sched_ws) >= 1 && support::Spawn::read(&sched_ws).is_some()
    })
    .await;
    let sched_first = support::Spawn::read(&sched_ws).expect("first scheduled spawn");
    assert_eq!(sched_first.flag("--model"), Some("claude-opus-4-6"));
    assert_eq!(sched_first.flag("--effort"), Some("high"));
    assert_eq!(sched_first.flag("--permission-mode"), Some("auto"));
    let sched_id = sched_first.flag("--session-id").expect("session id").to_string();
    common::seed_transcript(
        &managed,
        "-sched-ws",
        &sched_id,
        &[json!({
            "type": "user",
            "cwd": sched_ws.to_string_lossy(),
            "timestamp": "2026-12-03T10:00:00.000Z",
            "message": {"role": "user", "content": "scheduled tick"},
        })],
    );
    // Wait for first scheduled resident to exit cleanly (`exit_after_turn`).
    let pid1 = read_pid(&sched_ws);
    common::wait_for("scheduled resident exit", Duration::from_secs(15), || {
        !droppen_base::procs::alive(pid1)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Cold-resume the scheduled session via agent bus (no flags): all three settings preserved!
    let token = droppen_drive::agents::mint_token_with_secret(
        &secret,
        DEFAULT_INSTANCE,
        droppen_sessions::Source::Claude,
        CALLER_ID,
    );
    let send_body = json!({
        "target": format!("claude/{sched_id}"),
        "message": "cold resume scheduled session",
    })
    .to_string();
    let (status, raw) = http_agent_post(server.addr, "/api/agents/send", &token, &send_body).await;
    assert_eq!(status, 200, "cold resume scheduled: {raw}");
    common::wait_for("scheduled session second spawn", Duration::from_secs(20), || {
        support::call_count(&sched_ws) >= 2 && support::Spawn::read(&sched_ws).is_some()
    })
    .await;
    let sched_second = support::Spawn::read(&sched_ws).expect("second scheduled spawn");
    assert_eq!(sched_second.flag("--resume"), Some(sched_id.as_str()));
    assert_eq!(sched_second.flag("--model"), Some("claude-opus-4-6"));
    assert_eq!(sched_second.flag("--effort"), Some("high"));
    assert_eq!(sched_second.flag("--permission-mode"), Some("auto"));

    server.kill().await;
}

async fn http_plain_post(addr: std::net::SocketAddr, path: &str, body: &str) -> (u16, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(addr).await.expect("connect server");
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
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

/// 4. `sessionOnly` sets a mode for the one session: a new one starts as it
///    would have, and another session is as it was.
#[tokio::test]
async fn a_mode_set_for_one_session_alone_changes_nothing_else() {
    let probe = Probe::start().await;
    let put = |id: &'static str, query: &'static str, mode: &'static str| {
        let probe = &probe;
        async move {
            let path = format!("/api/composer-prefs/claude/{id}{query}");
            probe.send_ok("PUT", &path, json!({ "permission": mode }), 200).await
        }
    };
    put(CALLER_ID, "", "plan").await;
    put(OLD_SESSION_ID, "", "auto").await;
    let answered = put(OLD_SESSION_ID, "?sessionOnly=true", "acceptEdits").await;
    for prefs in [answered, probe.get_json("/api/composer-prefs").await] {
        let mode_of = |id: &str| prefs["sessions"][format!("claude/{id}")]["permission"].clone();
        assert_eq!(mode_of(OLD_SESSION_ID), "acceptEdits", "{prefs}");
        assert_eq!(mode_of(CALLER_ID), "plan", "{prefs}");
        assert_eq!(prefs["defaults"]["claude"]["permission"], "auto", "{prefs}");
    }
    let prefs = put(OLD_SESSION_ID, "?sessionOnly=false", "acceptEdits").await;
    assert_eq!(prefs["defaults"]["claude"]["permission"], "acceptEdits", "said out loud, as without it: {prefs}");
    probe.stop().await;
}
