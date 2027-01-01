//! End-to-end HTTP regressions verifying that cross-session `send_message`
//! (`deliver`) and scheduled `send_message` runs honor a live permission pick
//! change on an already-running session process.

use crate::support;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use droppen_instance::instance::DEFAULT_INSTANCE;
use droppen_sessions::Source;
use serde_json::{json, Value};
use support::common::{self, http_json, RunsCleanupGuard as CleanupGuard};
use support::Probe;

const LEADER_ID: &str = "eeeeeeee-1111-4111-8111-eeeeeeeeeeee";
const FAKE_AGENT: &str = include_str!("../support/fake_acp_agent.py");

fn install_fake_acp(home: &Path) -> PathBuf {
    let bin = home.join("bin");
    std::fs::create_dir_all(&bin).expect("fake bin dir");
    let fake_acp = bin.join("fake-acp-agent");
    std::fs::write(&fake_acp, FAKE_AGENT).expect("write fake acp");
    std::fs::set_permissions(&fake_acp, std::fs::Permissions::from_mode(0o755)).expect("chmod fake acp");
    fake_acp
}

async fn setup_server(home: &Path) -> (common::Spawned, String, PathBuf) {
    let probe = Probe::start_at(home).await;
    let leader_dir = home.join("leader");
    std::fs::create_dir_all(&leader_dir).expect("leader dir");
    let managed = probe.managed_root();
    probe.seed_session(&managed, LEADER_ID, &leader_dir);
    let secret = probe.bus_secret().await;
    probe.stop().await;

    let fake_acp = install_fake_acp(home);
    let token = droppen_drive::agents::mint_token_with_secret(&secret, DEFAULT_INSTANCE, Source::Claude, LEADER_ID);
    let server = common::spawn_server(home, DEFAULT_INSTANCE, &[("DROPPEN_RESIDENT_IDLE_MS", "60000")]).await;
    (server, token, fake_acp)
}

fn call_log(ws: &Path) -> Vec<Value> {
    std::fs::read_to_string(ws.join("agent-calls.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect()
}

fn prompt_count(ws: &Path) -> usize {
    call_log(ws)
        .into_iter()
        .filter(|entry| entry["method"] == "session/prompt")
        .count()
}

fn mode_switches(ws: &Path) -> Vec<String> {
    call_log(ws)
        .into_iter()
        .filter_map(|entry| match entry["method"].as_str() {
            Some("session/set_config_option") if entry["params"]["configId"] == "mode" => {
                entry["params"]["value"].as_str().map(str::to_owned)
            }
            Some("session/set_mode") => entry["params"]["modeId"].as_str().map(str::to_owned),
            _ => None,
        })
        .collect()
}

async fn wait_for_turn(addr: std::net::SocketAddr, ws: &Path, id: &str, expected_prompts: usize) -> Value {
    let path = format!("/api/sessions/acp/{id}");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(12);
    loop {
        if prompt_count(ws) >= expected_prompts {
            let (st, detail) = http_json(addr, "GET", &path, None, None).await;
            if st == 200 && detail["summary"]["resident"]["phase"] == "idle" {
                return detail;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {expected_prompts} prompts and idle resident (prompts={})",
            prompt_count(ws)
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn start_live_yolo_acp_session(addr: std::net::SocketAddr, fake_acp: &Path, ws: &Path) -> String {
    let (st, body) = http_json(
        addr,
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
        addr,
        "POST",
        "/api/sessions/new",
        None,
        Some(&json!({
            "source": "acp",
            "acpAgent": "yoloagent",
            "cwd": ws.to_string_lossy(),
            "text": "initial turn in yolo",
            "permission": "yolo",
        })),
    )
    .await;
    assert_eq!(st, 200, "start acp session: {created}");
    let id = created["id"].as_str().expect("session id").to_string();

    let (st, body) = http_json(
        addr,
        "PUT",
        &format!("/api/composer-prefs/acp/{id}"),
        None,
        Some(&json!({ "permission": "yolo" })),
    )
    .await;
    assert_eq!(st, 200, "save initial yolo pick: {body}");

    let detail = wait_for_turn(addr, ws, &id, 1).await;
    assert_eq!(detail["summary"]["resident"]["permissionMode"], "yolo");
    id
}

/// Real cross-session `send_message` (`POST /api/agents/send` -> `deliver` ->
/// fake ACP agent) switches a live `yolo` process to `plan` after the user
/// changes the session's stored permission pick.
#[tokio::test]
async fn cross_session_send_message_honors_live_permission_change_on_running_acp_session() {
    let home = tempfile::tempdir().expect("tempdir");
    let _cleanup = CleanupGuard::new(home.path());
    let (server, token, fake_acp) = setup_server(home.path()).await;
    let ws = home.path().join("acp-ws");
    std::fs::create_dir_all(&ws).expect("acp ws");

    let id = start_live_yolo_acp_session(server.addr, &fake_acp, &ws).await;

    let (st, body) = http_json(
        server.addr,
        "PUT",
        &format!("/api/composer-prefs/acp/{id}"),
        None,
        Some(&json!({ "permission": "plan" })),
    )
    .await;
    assert_eq!(st, 200, "save plan pick: {body}");

    let (st, sent) = http_json(
        server.addr,
        "POST",
        "/api/agents/send",
        Some(&token),
        Some(&json!({
            "target": format!("acp/{id}"),
            "message": "cross-session follow-up without permission",
        })),
    )
    .await;
    assert_eq!(st, 200, "cross-session send: {sent}");

    let detail = wait_for_turn(server.addr, &ws, &id, 2).await;
    assert_eq!(mode_switches(&ws), vec!["yolo", "plan"]);
    assert_eq!(detail["summary"]["resident"]["permissionMode"], "plan");

    drop(server);
}

/// Real scheduled `send_message` (`POST /api/schedules` + `run` -> `deliver` ->
/// fake ACP agent) switches a live `yolo` process to `plan` after the user
/// changes the session's stored permission pick.
#[tokio::test]
async fn scheduled_send_message_honors_live_permission_change_on_running_acp_session() {
    let home = tempfile::tempdir().expect("tempdir");
    let _cleanup = CleanupGuard::new(home.path());
    let (server, _token, fake_acp) = setup_server(home.path()).await;
    let ws = home.path().join("acp-ws");
    std::fs::create_dir_all(&ws).expect("acp ws");

    let id = start_live_yolo_acp_session(server.addr, &fake_acp, &ws).await;

    let (st, sched) = http_json(
        server.addr,
        "POST",
        "/api/schedules",
        None,
        Some(&json!({
            "name": "ping live acp",
            "trigger": { "cron": "0 9 * * *" },
            "action": {
                "kind": "send_message",
                "target": format!("acp/{id}"),
                "message": "scheduled follow-up without permission",
            }
        })),
    )
    .await;
    assert_eq!(st, 200, "create schedule: {sched}");
    let sched_id = sched["id"].as_str().expect("schedule id").to_string();

    let (st, body) = http_json(
        server.addr,
        "PUT",
        &format!("/api/composer-prefs/acp/{id}"),
        None,
        Some(&json!({ "permission": "plan" })),
    )
    .await;
    assert_eq!(st, 200, "save plan pick: {body}");

    let (st, run) = http_json(
        server.addr,
        "POST",
        &format!("/api/schedules/{sched_id}/run"),
        None,
        Some(&json!({})),
    )
    .await;
    assert_eq!(st, 200, "run schedule: {run}");

    let detail = wait_for_turn(server.addr, &ws, &id, 2).await;
    assert_eq!(mode_switches(&ws), vec!["yolo", "plan"]);
    assert_eq!(detail["summary"]["resident"]["permissionMode"], "plan");

    drop(server);
}

/// Five consecutive stale-pick refusals on a dangerous live session record a
/// single `Skipped saved permission mode "..."` notice, and saving a supported
/// permission pick via `PUT /api/composer-prefs` clears it immediately.
#[tokio::test]
async fn stale_dangerous_refusal_dedups_notice_and_clears_on_new_pick() {
    let home = tempfile::tempdir().expect("tempdir");
    let _cleanup = CleanupGuard::new(home.path());
    let (server, token, fake_acp) = setup_server(home.path()).await;
    let ws = home.path().join("acp-ws");
    std::fs::create_dir_all(&ws).expect("acp ws");

    let id = start_live_yolo_acp_session(server.addr, &fake_acp, &ws).await;

    let (st, body) = http_json(
        server.addr,
        "PUT",
        &format!("/api/composer-prefs/acp/{id}"),
        None,
        Some(&json!({ "permission": "removed-mode" })),
    )
    .await;
    assert_eq!(st, 200, "save removed-mode pick: {body}");

    for i in 0..5 {
        let (st, sent) = http_json(
            server.addr,
            "POST",
            "/api/agents/send",
            Some(&token),
            Some(&json!({
                "target": format!("acp/{id}"),
                "message": format!("refused message {i}"),
            })),
        )
        .await;
        assert_eq!(st, 200, "send refused {i}: {sent}");
    }

    let mut notices = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        let (st, detail) = http_json(server.addr, "GET", &format!("/api/sessions/acp/{id}"), None, None).await;
        if st == 200 {
            let list: Vec<String> = detail["notices"]
                .as_array()
                .map(|arr| arr.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
                .unwrap_or_default();
            let idle = detail["summary"]["activity"] == "idle";
            let queue_empty = detail["summary"]["resident"]["queuedMessages"]
                .as_array()
                .is_none_or(|arr| arr.is_empty());
            if idle && queue_empty && !list.is_empty() {
                notices = list;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert_eq!(notices.len(), 1, "5 refusals must produce exactly 1 notice: {notices:?}");
    assert!(
        notices[0].starts_with("Skipped saved permission mode \"removed-mode\"") && notices[0].contains("yolo"),
        "unexpected refusal notice: {:?}",
        notices[0]
    );

    let (st, body) = http_json(
        server.addr,
        "PUT",
        &format!("/api/composer-prefs/acp/{id}"),
        None,
        Some(&json!({ "permission": "plan" })),
    )
    .await;
    assert_eq!(st, 200, "save plan pick: {body}");

    let (st, detail) = http_json(server.addr, "GET", &format!("/api/sessions/acp/{id}"), None, None).await;
    assert_eq!(st, 200, "session detail: {detail}");
    let after_pick: Vec<String> = detail["notices"]
        .as_array()
        .map(|arr| arr.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
        .unwrap_or_default();
    assert!(after_pick.is_empty(), "picking a supported mode must clear the refusal notice: {after_pick:?}");

    drop(server);
}
