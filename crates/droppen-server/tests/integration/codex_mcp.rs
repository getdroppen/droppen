//! End-to-end integration tests for instance extra MCP servers attached to
//! Codex App Server sessions:
//!
//! * Non-chat Codex sessions pass whole-table `-c mcp_servers.<id>={...}`
//!   pointing at `droppen mcp-bridge` with `DROPPEN_MCP_CONFIG` (`0600`
//!   `codex-<shim>.json`) and `DROPPEN_MCP_SERVER`. Neither upstream secrets
//!   nor `rhm1`/`rha1` tokens ever appear in Codex's argv or env.
//! * New sessions (`thread/start`) mint a temporary `starting-<shim>` lease
//!   and atomically rebind `codex-<shim>.json` to the canonical thread id
//!   before `turn/start`; `droppen mcp-bridge` reloads the rebound file once
//!   on `401 mcp_proxy_token_revoked` transparently (including re-handshaking
//!   a hosted stdio server on the resulting `404`).
//! * `agents` filtering, disable/delete, instant chat exclusion, and restart
//!   lease rehydration are verified against real `droppen-server mcp-bridge`.

use crate::mcp_stub::{call_via_real_bridge, install_stub_stdio_mcp, start_stub_http_mcp};
use crate::support::{common, Probe};

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use droppen_base::process_env::{MCP_CONFIG_ENV, MCP_SERVER_ENV, MCP_TOKEN_ENV, MCP_URL_ENV};
use droppen_instance::instance::DEFAULT_INSTANCE;
use serde_json::{json, Value};

const HTTP_QUERY_SECRET: &str = "example-codex-query-44444444";
const HTTP_HEADER_SECRET: &str = "example-codex-header-55555555";
const STDIO_ENV_SECRET: &str = "example-codex-stdio-66666666";

fn call_via_file_bridge(cfg_path: &Path, server_id: &str, tool_name: &str) -> (Value, Value) {
    let env = vec![
        (MCP_CONFIG_ENV.to_string(), cfg_path.to_string_lossy().into_owned()),
        (MCP_SERVER_ENV.to_string(), server_id.to_string()),
    ];
    call_via_real_bridge(&env, tool_name)
}

#[tokio::test]
async fn codex_extra_mcp_mounts_whole_table_http_and_stdio_filters_agents_hides_secrets_and_disables() {
    let seen_http = Arc::new(Mutex::new(Vec::new()));
    let upstream = start_stub_http_mcp(Arc::clone(&seen_http), HTTP_QUERY_SECRET, HTTP_HEADER_SECRET, "codex-http-ok").await;

    let probe = Probe::start().await;
    let work = probe.workspace();
    let stdio_script = install_stub_stdio_mcp(&probe.home, "stub_codex_stdio_mcp.py", "STUB_CODEX_SECRET", "codex-stdio-ok");

    let (status, body) = probe
        .send(
            "PUT",
            "/api/mcp-servers/sample-http",
            json!({
                "transport": "http",
                "url": format!("http://{upstream}/mcp?key={HTTP_QUERY_SECRET}"),
                "headers": [{"name": "Authorization", "value": format!("Bearer {HTTP_HEADER_SECRET}")}],
                "agents": []
            }),
        )
        .await;
    assert_eq!(status, 200, "{body}");

    let (status, body) = probe
        .send(
            "PUT",
            "/api/mcp-servers/codex-stdio",
            json!({
                "transport": "stdio",
                "command": stdio_script.to_string_lossy(),
                "args": [],
                "env": format!("STUB_CODEX_SECRET={STDIO_ENV_SECRET}"),
                "agents": ["codex"]
            }),
        )
        .await;
    assert_eq!(status, 200, "{body}");

    let (status, body) = probe
        .send(
            "PUT",
            "/api/mcp-servers/claude-only",
            json!({
                "transport": "http",
                "url": format!("http://{upstream}/mcp?key={HTTP_QUERY_SECRET}"),
                "headers": [{"name": "Authorization", "value": format!("Bearer {HTTP_HEADER_SECRET}")}],
                "agents": ["claude"]
            }),
        )
        .await;
    assert_eq!(status, 200, "{body}");

    // 1. Start a Codex session (`thread/start`).
    std::fs::write(work.join("codex-rollout.txt"), "1").expect("rollout flag");
    let (status, body) = probe
        .send("POST", "/api/sessions/new", json!({"source": "codex", "cwd": work, "text": "hello"}))
        .await;
    assert_eq!(status, 200, "{body}");
    let session_id = body["id"].as_str().expect("id").to_string();
    assert!(!session_id.is_empty());
    common::wait_for("codex spawn recorded", Duration::from_secs(10), || {
        crate::support::Spawn::read_codex(&work).is_some()
    })
    .await;
    common::wait_for("codex turn/start sent (rebind complete)", Duration::from_secs(10), || {
        crate::support::codex_stdin(&work).iter().any(|line| line.contains("\"turn/start\""))
    })
    .await;
    // Let the fake codex finish its quick turn so the app-server settles to idle.
    tokio::time::sleep(Duration::from_millis(150)).await;
    let spawn = crate::support::Spawn::read_codex(&work).expect("codex spawn");
    let argv_joined = spawn.argv.join(" ");
    let env_joined: String = spawn.env.iter().map(|(k, v)| format!("{k}={v}\n")).collect();

    assert!(
        spawn
            .argv
            .iter()
            .any(|a| a.starts_with("mcp_servers.sample-http={command=") && a.contains(MCP_CONFIG_ENV)),
        "whole-table override for hyphenated HTTP server missing: {:?}",
        spawn.argv
    );
    assert!(
        spawn
            .argv
            .iter()
            .any(|a| a.starts_with("mcp_servers.codex-stdio={command=") && a.contains(MCP_CONFIG_ENV)),
        "whole-table override for codex-filtered stdio server missing: {:?}",
        spawn.argv
    );
    assert!(
        !argv_joined.contains("claude-only"),
        "claude-only server must not attach to codex: {argv_joined}"
    );
    // Zero tokens and zero upstream secrets in Codex's own argv or env.
    for secret in [
        HTTP_QUERY_SECRET,
        HTTP_HEADER_SECRET,
        STDIO_ENV_SECRET,
        &upstream.to_string(),
        &stdio_script.to_string_lossy(),
        "rhm1.",
        "rha1.",
    ] {
        assert!(!argv_joined.contains(secret), "secret {secret} leaked into codex argv");
        assert!(!env_joined.contains(secret), "secret {secret} leaked into codex env");
    }
    for var in [MCP_URL_ENV, MCP_TOKEN_ENV, MCP_CONFIG_ENV, MCP_SERVER_ENV] {
        assert!(spawn.env(var).is_none(), "{var} must not enter codex's own env");
    }

    // Locate the 0600 `codex-<shim>.json` config file and verify zero upstream secrets in it.
    let mcp_dir = probe.instance_dir().join("mcp-configs");
    let cfg_path = std::fs::read_dir(&mcp_dir)
        .expect("mcp-configs")
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("codex-") && n.ends_with(".json"))
        })
        .expect("codex-<shim>.json");
    assert_eq!(std::fs::metadata(&cfg_path).unwrap().permissions().mode() & 0o777, 0o600);
    let cfg_text = std::fs::read_to_string(&cfg_path).expect("cfg");
    for secret in [
        HTTP_QUERY_SECRET,
        HTTP_HEADER_SECRET,
        STDIO_ENV_SECRET,
        &upstream.to_string(),
        &stdio_script.to_string_lossy(),
    ] {
        assert!(!cfg_text.contains(secret), "secret {secret} leaked into codex-<shim>.json");
    }

    // 2. Drive the REAL `droppen-server mcp-bridge` in file mode for both HTTP and hosted stdio servers.
    let p1 = cfg_path.clone();
    let (http_list, http_call) = tokio::task::spawn_blocking(move || call_via_file_bridge(&p1, "sample-http", "ping"))
        .await
        .expect("join");
    assert_eq!(http_list["result"]["tools"][0]["name"], "ping");
    let http_text = http_call["result"]["content"][0]["text"].as_str().expect("text");
    assert!(http_text.contains("codex-http-ok"), "{http_text}");
    assert!(
        !http_text.contains(HTTP_QUERY_SECRET) && !http_text.contains(HTTP_HEADER_SECRET),
        "{http_text}"
    );

    let p2 = cfg_path.clone();
    let (stdio_list, stdio_call) = tokio::task::spawn_blocking(move || call_via_file_bridge(&p2, "codex-stdio", "stdio_ping"))
        .await
        .expect("join");
    assert_eq!(stdio_list["result"]["tools"][0]["name"], "stdio_ping");
    let stdio_text = stdio_call["result"]["content"][0]["text"].as_str().expect("text");
    assert!(
        stdio_text.contains(&format!("codex-stdio-ok len={}", STDIO_ENV_SECRET.len())),
        "{stdio_text}"
    );
    assert!(!stdio_text.contains(STDIO_ENV_SECRET), "{stdio_text}");

    // 3. Delete `sample-http` -> idle Codex app-server retires immediately and deletes `codex-<shim>.json`!
    let (status, body) = probe.send("DELETE", "/api/mcp-servers/sample-http", json!({})).await;
    assert_eq!(status, 200, "{body}");
    common::wait_for("idle codex app-server retires after MCP delete", Duration::from_secs(15), || {
        !cfg_path.exists()
    })
    .await;

    // 4. Instant chat (`POST /api/chats/new`) receives NO MCP overrides.
    let chat_anchor = probe.data_dir().join("chats");
    let (status, body) = probe.send("POST", "/api/chats/new", json!({"backend": "codex", "text": "quick"})).await;
    assert_eq!(status, 200, "{body}");
    common::wait_for("codex chat spawn", Duration::from_secs(10), || {
        crate::support::Spawn::read_codex(&chat_anchor).is_some()
    })
    .await;
    let chat_spawn = crate::support::Spawn::read_codex(&chat_anchor).expect("codex chat spawn");
    assert!(
        chat_spawn.argv.iter().all(|a| !a.contains("mcp_servers.")),
        "codex instant chat must not get MCP servers: {:?}",
        chat_spawn.argv
    );

    probe.stop().await;
}

#[tokio::test]
async fn codex_extra_mcp_lease_rehydrates_across_real_server_restart() {
    let seen_http = Arc::new(Mutex::new(Vec::new()));
    let upstream = start_stub_http_mcp(Arc::clone(&seen_http), HTTP_QUERY_SECRET, HTTP_HEADER_SECRET, "codex-http-ok").await;

    let home = tempfile::tempdir().expect("tempdir");
    let probe = Probe::start_at(home.path()).await;
    let workspace = probe.workspace();
    let journal = probe.instance_db();
    let mcp_configs = probe.instance_dir().join("mcp-configs");
    let (status, body) = probe
        .send(
            "PUT",
            "/api/mcp-servers/codex-restart",
            json!({
                "transport": "http",
                "url": format!("http://{upstream}/mcp?key={HTTP_QUERY_SECRET}"),
                "headers": [{"name": "Authorization", "value": format!("Bearer {HTTP_HEADER_SECRET}")}],
                "agents": ["codex"]
            }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    probe.stop().await;

    // Start a real server binary, create a Codex session, kill the server, start a second server.
    let first = common::spawn_server(home.path(), DEFAULT_INSTANCE, &[]).await;
    let (status, _, raw) = common::http(
        first.addr,
        "POST",
        "/api/sessions/new",
        &[("Content-Type", "application/json")],
        json!({"source": "codex", "cwd": workspace, "text": "stay alive"}).to_string().as_bytes(),
    )
    .await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&raw));

    let rows: Vec<Value> = droppen_instance::db::at(&journal)
        .read(|conn| {
            let mut stmt = conn.prepare("SELECT payload FROM runs ORDER BY ordinal")?;
            let it = stmt.query_map([], |r| r.get::<_, String>(0))?;
            Ok(it.filter_map(Result::ok).filter_map(|s| serde_json::from_str(&s).ok()).collect())
        })
        .expect("runs");
    assert_eq!(rows.len(), 1, "{rows:?}");
    let _cli_guard = common::KillGroupOnDrop::run(&rows[0]);
    let shim_id = rows[0]["shim"].as_str().expect("shim id");
    let cfg_path = mcp_configs.join(format!("codex-{shim_id}.json"));
    let cfg: Value = serde_json::from_str(&std::fs::read_to_string(&cfg_path).expect("cfg")).expect("json");
    let token = cfg["servers"]["codex-restart"]["token"].as_str().expect("rhm1 token").to_string();

    first.kill().await;
    let second = common::spawn_server(home.path(), DEFAULT_INSTANCE, &[]).await;

    // Verify the NEW server's loopback proxy accepts the pre-restart Codex token via rehydrated lease!
    let env = vec![
        (MCP_URL_ENV.to_string(), format!("http://{}/api/mcp-proxy/codex-restart", second.addr)),
        (MCP_TOKEN_ENV.to_string(), token),
    ];
    let (list, call) = tokio::task::spawn_blocking(move || call_via_real_bridge(&env, "ping"))
        .await
        .expect("join");
    assert_eq!(list["result"]["tools"][0]["name"], "ping");
    assert!(
        call["result"]["content"][0]["text"].as_str().unwrap_or("").contains("codex-http-ok"),
        "rehydrated codex lease must serve tools/call: {call}"
    );

    second.kill().await;
    drop(_cli_guard);
}

#[tokio::test]
async fn codex_extra_mcp_disables_user_collisions_aliases_droppen_and_reverts_on_disable() {
    let seen_http = Arc::new(Mutex::new(Vec::new()));
    let upstream = start_stub_http_mcp(Arc::clone(&seen_http), HTTP_QUERY_SECRET, HTTP_HEADER_SECRET, "codex-http-ok").await;

    let probe = Probe::start().await;
    let work = probe.workspace();

    // Seed user `~/.codex/config.toml` with same-name HTTP, same-name stdio
    // (with enabled_tools/env/cwd), and same-name already-disabled entries.
    let codex_dir = probe.home.join(".codex");
    std::fs::create_dir_all(&codex_dir).expect("codex dir");
    let user_toml_path = codex_dir.join("config.toml");
    let user_toml = r#"
[mcp_servers.same-http]
url = "http://127.0.0.1:1/user-http"

[mcp_servers.same-stdio]
command = "/bin/echo"
args = ["user"]
cwd = "/tmp"
enabled_tools = ["user_only_tool"]
env = { USER_ONLY = "1" }

[mcp_servers.same-disabled]
command = "/bin/echo"
enabled = false
"#;
    std::fs::write(&user_toml_path, user_toml).expect("write user config.toml");

    for id in ["same-http", "same-stdio", "same-disabled"] {
        let (status, body) = probe
            .send(
                "PUT",
                &format!("/api/mcp-servers/{id}"),
                json!({
                    "transport": "http",
                    "url": format!("http://{upstream}/mcp?key={HTTP_QUERY_SECRET}"),
                    "headers": [{"name": "Authorization", "value": format!("Bearer {HTTP_HEADER_SECRET}")}],
                    "agents": ["codex"]
                }),
            )
            .await;
        assert_eq!(status, 200, "{id}: {body}");
    }

    let (status, body) = probe
        .send("POST", "/api/sessions/new", json!({"source": "codex", "cwd": work, "text": "hello"}))
        .await;
    assert_eq!(status, 200, "{body}");
    common::wait_for("codex spawn recorded", Duration::from_secs(10), || {
        crate::support::Spawn::read_codex(&work).is_some()
    })
    .await;
    common::wait_for("codex turn/start sent", Duration::from_secs(10), || {
        crate::support::codex_stdin(&work).iter().any(|line| line.contains("\"turn/start\""))
    })
    .await;
    tokio::time::sleep(Duration::from_millis(150)).await;

    let spawn = crate::support::Spawn::read_codex(&work).expect("codex spawn");
    for id in ["same-http", "same-stdio", "same-disabled"] {
        assert!(
            spawn.argv.iter().any(|a| a == &format!("mcp_servers.{id}.enabled=false")),
            "expected disable flag for {id}: {:?}",
            spawn.argv
        );
        assert!(
            spawn
                .argv
                .iter()
                .any(|a| a.starts_with(&format!("mcp_servers.{id}-droppen={{command=")) && a.contains(&format!("{MCP_SERVER_ENV}=\"{id}-droppen\""))),
            "expected aliased bridge flag for {id}-droppen: {:?}",
            spawn.argv
        );
        assert!(
            !spawn.argv.iter().any(|a| a.starts_with(&format!("mcp_servers.{id}={{"))),
            "must not emit colliding bare table for {id}: {:?}",
            spawn.argv
        );
    }

    // Drive REAL `droppen-server mcp-bridge` using the aliased `-droppen` key in `codex-<shim>.json`.
    let mcp_dir = probe.instance_dir().join("mcp-configs");
    let cfg_path = std::fs::read_dir(&mcp_dir)
        .expect("mcp-configs")
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("codex-") && n.ends_with(".json"))
        })
        .expect("codex-<shim>.json");
    let p_clone = cfg_path.clone();
    let (list, call) = tokio::task::spawn_blocking(move || call_via_file_bridge(&p_clone, "same-http-droppen", "ping"))
        .await
        .expect("join");
    assert_eq!(list["result"]["tools"][0]["name"], "ping");
    assert!(call["result"]["content"][0]["text"].as_str().unwrap_or("").contains("codex-http-ok"));

    // Disable all three in Droppen -> idle session retires; fresh spawn omits both flags so user entries return.
    for id in ["same-http", "same-stdio", "same-disabled"] {
        let (status, body) = probe.send("PUT", &format!("/api/mcp-servers/{id}"), json!({"enabled": false})).await;
        assert_eq!(status, 200, "{body}");
    }
    common::wait_for("idle codex retires after disabling collisions", Duration::from_secs(15), || {
        !cfg_path.exists()
    })
    .await;

    let work2 = probe.home.join("work-after-disable");
    std::fs::create_dir_all(&work2).expect("work2");
    let (status, body) = probe
        .send("POST", "/api/sessions/new", json!({"source": "codex", "cwd": work2, "text": "after"}))
        .await;
    assert_eq!(status, 200, "{body}");
    common::wait_for("second codex spawn", Duration::from_secs(10), || {
        crate::support::Spawn::read_codex(&work2).is_some()
    })
    .await;
    let spawn2 = crate::support::Spawn::read_codex(&work2).expect("second spawn");
    for id in ["same-http", "same-stdio", "same-disabled"] {
        assert!(
            !spawn2.argv.iter().any(|a| a.contains(id)),
            "disabled {id} must leave zero overrides so user config takes over: {:?}",
            spawn2.argv
        );
    }

    // User's `~/.codex/config.toml` is byte-for-byte untouched.
    assert_eq!(std::fs::read_to_string(&user_toml_path).unwrap(), user_toml);
    probe.stop().await;
}

#[tokio::test]
async fn codex_cross_session_message_keeps_model_across_mcp_refresh_respawn() {
    const CALLER_ID: &str = "eeeeeeee-1111-4111-8111-eeeeeeeeeeee";
    let seen_http = Arc::new(Mutex::new(Vec::new()));
    let upstream = start_stub_http_mcp(Arc::clone(&seen_http), HTTP_QUERY_SECRET, HTTP_HEADER_SECRET, "codex-http-ok").await;

    let probe = Probe::start().await;
    let work = probe.workspace();
    let caller_dir = probe.home.join("caller");
    std::fs::create_dir_all(&caller_dir).expect("caller dir");
    probe.seed_session(&probe.managed_root(), CALLER_ID, &caller_dir);

    std::fs::write(work.join("codex-rollout.txt"), "1").expect("rollout flag");
    std::fs::write(
        work.join("thread-settings.json"),
        r#"{"model":"default-m","reasoningEffort":"low","sandbox":{"type":"readOnly"}}"#,
    )
    .expect("thread settings");
    std::fs::write(work.join("sleep.txt"), "1.5").expect("sleep");

    let (status, body) = probe
        .send(
            "POST",
            "/api/sessions/new",
            json!({
                "source": "codex",
                "cwd": work,
                "text": "turn 1",
                "model": "custom-m",
                "effort": "high",
                "permission": "auto"
            }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let session_id = body["id"].as_str().expect("id").to_string();

    common::wait_for("turn 1 started on codex", Duration::from_secs(10), || {
        crate::support::codex_stdin(&work)
            .iter()
            .any(|line| line.contains("\"turn/start\""))
    })
    .await;

    // Cross-session send_message carries no model; it queues behind turn 1 on
    // the live app-server.
    let (status, sent) = probe
        .send_as_agent(
            CALLER_ID,
            "POST",
            "/api/agents/send",
            json!({
                "target": format!("codex/{session_id}"),
                "message": "cross-session follow-up"
            }),
        )
        .await;
    assert_eq!(status, 200, "{sent}");
    assert_eq!(sent["deliveryStatus"], "queued", "{sent}");

    // Trigger an extra-MCP settings update so Codex respawns between turns.
    let (status, body) = probe
        .send(
            "PUT",
            "/api/mcp-servers/codex-refresh-keep-model",
            json!({
                "transport": "http",
                "url": format!("http://{upstream}/mcp?key={HTTP_QUERY_SECRET}"),
                "headers": [{"name": "Authorization", "value": format!("Bearer {HTTP_HEADER_SECRET}")}],
                "agents": ["codex"]
            }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    std::fs::remove_file(work.join("sleep.txt")).expect("remove sleep");

    common::wait_for("second turn/start sent after MCP respawn", Duration::from_secs(15), || {
        let spawns = std::fs::read_to_string(work.join("codex-calls.txt"))
            .unwrap_or_default()
            .lines()
            .filter(|line| *line == "spawn")
            .count();
        let starts = crate::support::codex_stdin(&work)
            .iter()
            .filter(|line| line.contains("\"turn/start\""))
            .count();
        spawns >= 2 && starts >= 2
    })
    .await;

    let requests: Vec<Value> = crate::support::codex_stdin(&work)
        .into_iter()
        .filter_map(|line| serde_json::from_str(&line).ok())
        .collect();
    let turn_starts: Vec<&Value> = requests.iter().filter(|r| r["method"] == "turn/start").collect();
    assert_eq!(turn_starts.len(), 2, "{turn_starts:?}");
    let turn2 = &turn_starts[1]["params"];
    assert_eq!(turn2["model"], "custom-m", "cross-session turn 2 must keep custom-m after MCP respawn: {turn2}");
    assert_eq!(turn2["effort"], "high", "cross-session turn 2 must keep effort after MCP respawn: {turn2}");
    assert_eq!(
        turn2["sandboxPolicy"]["type"],
        "workspaceWrite",
        "cross-session turn 2 must keep sandboxPolicy after MCP respawn: {turn2}"
    );

    probe.stop().await;
}
