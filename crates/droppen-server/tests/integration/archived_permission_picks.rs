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

fn install_fake_acp_and_agy(home: &Path) -> (String, PathBuf) {
    let bin = home.join("fake-bin");
    std::fs::create_dir_all(&bin).expect("fake bin dir");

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
