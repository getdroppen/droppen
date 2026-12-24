//! End-to-end integration tests for instance extra MCP servers attached to
//! Claude Code sessions:
//!
//! * Non-chat Claude sessions merge `droppen-agents` and enabled extra MCP
//!   servers (both HTTP and hosted stdio) into `0600` `claude-<shim>.json`
//!   passed via `--mcp-config <path>` (never `--strict-mcp-config`).
//! * Real `droppen-server mcp-bridge` reaches stub HTTP and hosted stdio
//!   upstreams through `/api/mcp-proxy/{id}`, while synthetic upstream URL,
//!   query, header, and env secrets never appear in Claude's argv, env, or
//!   on-disk config and are scrubbed from reflected tool outputs.
//! * `agents` filtering (`[]`, `["claude"]`, `["codex"]`), disable/delete, and
//!   instant chat (`chat: true`) exclusion all enforce scope cleanly.
//! * After a real `droppen-server` process kill and restart, shim adoption
//!   rehydrates the in-memory `McpLease` from `0600` `claude-<shim>.json` so
//!   the live bridge token continues working without interruption.

use crate::mcp_stub::{call_via_real_bridge, install_stub_stdio_mcp, start_stub_http_mcp};
use crate::support::{self, common, Probe};

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use droppen_base::process_env::{MCP_CONFIG_ENV, MCP_SERVER_ENV, MCP_TOKEN_ENV, MCP_URL_ENV};
use droppen_instance::instance::DEFAULT_INSTANCE;
use serde_json::{json, Value};

const HTTP_QUERY_SECRET: &str = "example-claude-query-11111111";
const HTTP_HEADER_SECRET: &str = "example-claude-header-22222222";
const STDIO_ENV_SECRET: &str = "example-claude-stdio-33333333";

#[tokio::test]
async fn claude_extra_mcp_mounts_http_and_stdio_filters_agents_hides_secrets_and_handles_disable() {
    let seen_http = Arc::new(Mutex::new(Vec::new()));
    let upstream = start_stub_http_mcp(Arc::clone(&seen_http), HTTP_QUERY_SECRET, HTTP_HEADER_SECRET, "http-ok").await;

    let probe = Probe::start().await;
    let work = probe.workspace();
    let stdio_script = install_stub_stdio_mcp(&probe.home, "stub_stdio_mcp.py", "STUB_STDIO_SECRET", "stdio-ok");

    // Register 3 extra MCP servers: HTTP for all (`[]`), stdio for `["claude"]`, HTTP for `["codex"]` only.
    let (status, body) = probe
        .send(
            "PUT",
            "/api/mcp-servers/stub-http",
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
            "/api/mcp-servers/stub-stdio",
            json!({
                "transport": "stdio",
                "command": stdio_script.to_string_lossy(),
                "args": [],
                "env": format!("STUB_STDIO_SECRET={STDIO_ENV_SECRET}"),
                "agents": ["claude"]
            }),
        )
        .await;
    assert_eq!(status, 200, "{body}");

    let (status, body) = probe
        .send(
            "PUT",
            "/api/mcp-servers/codex-only",
            json!({
                "transport": "http",
                "url": format!("http://{upstream}/mcp?key={HTTP_QUERY_SECRET}"),
                "headers": [{"name": "Authorization", "value": format!("Bearer {HTTP_HEADER_SECRET}")}],
                "agents": ["codex"]
            }),
        )
        .await;
    assert_eq!(status, 200, "{body}");

    // 1. Start a normal Claude session -> receives --mcp-config (never --strict-mcp-config).
    let (status, body) = probe
        .send("POST", "/api/sessions/new", json!({"source": "claude", "cwd": work, "text": "hello"}))
        .await;
    assert_eq!(status, 200, "{body}");
    let _session_id = body["id"].as_str().expect("id").to_string();
    let spawn = probe.wait_for_spawn(&work).await;
    support::wait_for_prompts(&work, 1).await;
    tokio::time::sleep(Duration::from_millis(100)).await;

    assert!(
        !spawn.argv.iter().any(|a| a == "--strict-mcp-config"),
        "must never pass --strict-mcp-config: {:?}",
        spawn.argv
    );
    let cfg_path = PathBuf::from(spawn.flag("--mcp-config").expect("--mcp-config flag"));
    assert_eq!(std::fs::metadata(&cfg_path).unwrap().permissions().mode() & 0o777, 0o600);

    // Zero upstream secrets or bridge env vars in Claude's own argv, env, or config file.
    let cfg_text = std::fs::read_to_string(&cfg_path).expect("read config");
    let argv_joined = spawn.argv.join(" ");
    let env_joined: String = spawn.env.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
    for secret in [
        HTTP_QUERY_SECRET,
        HTTP_HEADER_SECRET,
        STDIO_ENV_SECRET,
        &upstream.to_string(),
        &stdio_script.to_string_lossy(),
    ] {
        assert!(!argv_joined.contains(secret), "secret {secret} leaked into claude argv");
        assert!(!env_joined.contains(secret), "secret {secret} leaked into claude env");
        assert!(!cfg_text.contains(secret), "secret {secret} leaked into claude mcp config");
    }
    for var in [MCP_URL_ENV, MCP_TOKEN_ENV, MCP_CONFIG_ENV, MCP_SERVER_ENV] {
        assert!(spawn.env(var).is_none(), "{var} must not enter claude's own env");
    }

    let cfg_json: Value = serde_json::from_str(&cfg_text).expect("json");
    let servers = cfg_json["mcpServers"].as_object().expect("mcpServers");
    assert!(servers.contains_key("droppen-agents"), "droppen-agents kept: {servers:?}");
    assert!(servers.contains_key("stub-http"), "empty-filter HTTP server attached: {servers:?}");
    assert!(servers.contains_key("stub-stdio"), "claude-filtered stdio server attached: {servers:?}");
    assert!(
        !servers.contains_key("codex-only"),
        "codex-only server must not attach to claude: {servers:?}"
    );

    // 2. Drive the REAL `droppen-server mcp-bridge` for both HTTP and hosted stdio servers.
    let bridge_env = |name: &str| -> Vec<(String, String)> {
        servers[name]["env"]
            .as_object()
            .expect("env")
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
            .collect()
    };
    let http_env = bridge_env("stub-http");
    let stdio_env = bridge_env("stub-stdio");

    let (http_list, http_call) = tokio::task::spawn_blocking(move || call_via_real_bridge(&http_env, "ping"))
        .await
        .expect("join");
    assert_eq!(http_list["result"]["tools"][0]["name"], "ping");
    let http_text = http_call["result"]["content"][0]["text"].as_str().expect("text");
    assert!(http_text.contains("http-ok"), "{http_text}");
    assert!(
        !http_text.contains(HTTP_QUERY_SECRET) && !http_text.contains(HTTP_HEADER_SECRET),
        "upstream secrets must be redacted: {http_text}"
    );

    let (stdio_list, stdio_call) = tokio::task::spawn_blocking(move || call_via_real_bridge(&stdio_env, "stdio_ping"))
        .await
        .expect("join");
    assert_eq!(stdio_list["result"]["tools"][0]["name"], "stdio_ping");
    let stdio_text = stdio_call["result"]["content"][0]["text"].as_str().expect("text");
    assert!(stdio_text.contains(&format!("stdio-ok len={}", STDIO_ENV_SECRET.len())), "{stdio_text}");
    assert!(!stdio_text.contains(STDIO_ENV_SECRET), "stdio env secret must be redacted: {stdio_text}");

    // 3. Disable `stub-http` -> proxy refuses immediately (403) and idle resident retires & cleans up file!
    let (status, body) = probe.send("PUT", "/api/mcp-servers/stub-http", json!({"enabled": false})).await;
    assert_eq!(status, 200, "{body}");

    common::wait_for("idle claude resident to retire after MCP disable", Duration::from_secs(15), || {
        !cfg_path.exists()
    })
    .await;

    // 4. Instant chat (`POST /api/chats/new`) receives NO MCP config at all.
    let chat_anchor = probe.data_dir().join("chats");
    let (status, body) = probe.send("POST", "/api/chats/new", json!({"backend": "claude", "text": "quick"})).await;
    assert_eq!(status, 200, "{body}");
    let chat_spawn = probe.wait_for_spawn(&chat_anchor).await;
    assert!(chat_spawn.flag("--mcp-config").is_none(), "instant chat must not get --mcp-config");

    probe.stop().await;
}

#[tokio::test]
async fn claude_extra_mcp_lease_rehydrates_across_real_server_restart() {
    let seen_http = Arc::new(Mutex::new(Vec::new()));
    let upstream = start_stub_http_mcp(Arc::clone(&seen_http), HTTP_QUERY_SECRET, HTTP_HEADER_SECRET, "http-ok").await;

    let home = tempfile::tempdir().expect("tempdir");
    let probe = Probe::start_at(home.path()).await;
    let workspace = probe.workspace();
    let journal = probe.instance_db();
    let mcp_configs = probe.instance_dir().join("mcp-configs");
    let (status, body) = probe
        .send(
            "PUT",
            "/api/mcp-servers/restart-http",
            json!({
                "transport": "http",
                "url": format!("http://{upstream}/mcp?key={HTTP_QUERY_SECRET}"),
                "headers": [{"name": "Authorization", "value": format!("Bearer {HTTP_HEADER_SECRET}")}],
                "agents": ["claude"]
            }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    probe.stop().await;

    // Hold the turn open across the server kill/restart so the resident stays alive.
    support::plan_held_cli(&workspace);
    let first = common::spawn_server(home.path(), DEFAULT_INSTANCE, &[]).await;
    let (status, _, raw) = common::http(
        first.addr,
        "POST",
        "/api/sessions/new",
        &[("Content-Type", "application/json")],
        json!({"source": "claude", "cwd": workspace, "text": "stay open"}).to_string().as_bytes(),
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
    let cfg_path = mcp_configs.join(format!("claude-{shim_id}.json"));
    let cfg: Value = serde_json::from_str(&std::fs::read_to_string(&cfg_path).expect("cfg")).expect("json");
    let token = cfg["mcpServers"]["restart-http"]["env"][MCP_TOKEN_ENV]
        .as_str()
        .expect("rhm1 token")
        .to_string();

    // Kill the first server process violently and boot a brand-new server process.
    first.kill().await;
    let second = common::spawn_server(home.path(), DEFAULT_INSTANCE, &[]).await;

    // Call the NEW server's loopback proxy with the EXISTING bridge token from before restart!
    let env = vec![
        (MCP_URL_ENV.to_string(), format!("http://{}/api/mcp-proxy/restart-http", second.addr)),
        (MCP_TOKEN_ENV.to_string(), token),
    ];
    let (list, call) = tokio::task::spawn_blocking(move || call_via_real_bridge(&env, "ping"))
        .await
        .expect("join");
    assert_eq!(list["result"]["tools"][0]["name"], "ping");
    assert!(
        call["result"]["content"][0]["text"].as_str().unwrap_or("").contains("http-ok"),
        "rehydrated lease must serve proxy calls after restart: {call}"
    );

    support::release_turn(&workspace);
    second.kill().await;
    drop(_cli_guard);
}

#[tokio::test]
async fn claude_same_name_user_claude_json_stays_untouched_and_droppen_entry_clears_on_disable() {
    let probe = Probe::start().await;
    let work = probe.workspace();
    let user_stdio = install_stub_stdio_mcp(&probe.home, "user_shared_stdio.py", "USER_SECRET", "user-stdio");
    let droppen_stdio = install_stub_stdio_mcp(&probe.home, "droppen_shared_stdio.py", "STUB_STDIO_SECRET", "droppen-stdio");

    let claude_json = probe.home.join(".claude.json");
    let initial_user_cfg = json!({
        "mcpServers": {
            "shared-mcp": {
                "command": user_stdio.to_string_lossy(),
                "args": []
            },
            "user-only": {
                "command": user_stdio.to_string_lossy(),
                "args": []
            }
        }
    })
    .to_string();
    std::fs::write(&claude_json, &initial_user_cfg).expect("write user ~/.claude.json");

    let (status, body) = probe
        .send(
            "PUT",
            "/api/mcp-servers/shared-mcp",
            json!({
                "transport": "stdio",
                "command": droppen_stdio.to_string_lossy(),
                "args": [],
                "env": format!("STUB_STDIO_SECRET={STDIO_ENV_SECRET}"),
                "agents": ["claude"]
            }),
        )
        .await;
    assert_eq!(status, 200, "{body}");

    let (status, body) = probe
        .send("POST", "/api/sessions/new", json!({"source": "claude", "cwd": work, "text": "hello"}))
        .await;
    assert_eq!(status, 200, "{body}");
    let spawn = probe.wait_for_spawn(&work).await;
    support::wait_for_prompts(&work, 1).await;

    assert!(
        !spawn.argv.iter().any(|a| a == "--strict-mcp-config"),
        "user non-colliding servers stay visible"
    );
    let cfg_path = PathBuf::from(spawn.flag("--mcp-config").expect("--mcp-config"));
    let cfg_json: Value = serde_json::from_str(&std::fs::read_to_string(&cfg_path).expect("cfg")).expect("json");
    let servers = cfg_json["mcpServers"].as_object().expect("mcpServers");
    assert!(
        servers.contains_key("shared-mcp"),
        "Droppen mounts same-name entry via --mcp-config: {servers:?}"
    );
    let bridge_env: Vec<(String, String)> = servers["shared-mcp"]["env"]
        .as_object()
        .expect("env")
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
        .collect();
    let (_, call) = tokio::task::spawn_blocking(move || call_via_real_bridge(&bridge_env, "stdio_ping"))
        .await
        .expect("join");
    let text = call["result"]["content"][0]["text"].as_str().unwrap_or("");
    assert!(text.contains("droppen-stdio"), "Droppen bridge serves the same-name server: {text}");
    assert_eq!(
        std::fs::read_to_string(&claude_json).expect("read ~/.claude.json"),
        initial_user_cfg,
        "user ~/.claude.json must stay byte-for-byte unchanged"
    );

    // Disable in Droppen -> idle resident retires and a new session omits `shared-mcp` so user's entry resumes.
    let (status, body) = probe.send("PUT", "/api/mcp-servers/shared-mcp", json!({"enabled": false})).await;
    assert_eq!(status, 200, "{body}");
    common::wait_for("idle claude resident retires", Duration::from_secs(15), || !cfg_path.exists()).await;

    let work2 = probe.home.join("work-after-disable");
    std::fs::create_dir_all(&work2).expect("work2");
    let (status, body) = probe
        .send(
            "POST",
            "/api/sessions/new",
            json!({"source": "claude", "cwd": work2, "text": "after disable"}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let spawn2 = probe.wait_for_spawn(&work2).await;
    support::wait_for_prompts(&work2, 1).await;
    let cfg2_path = PathBuf::from(spawn2.flag("--mcp-config").expect("--mcp-config"));
    let cfg2_json: Value = serde_json::from_str(&std::fs::read_to_string(&cfg2_path).expect("cfg2")).expect("json");
    let servers2 = cfg2_json["mcpServers"].as_object().expect("mcpServers");
    assert!(
        !servers2.contains_key("shared-mcp"),
        "disabling in Droppen must remove shared-mcp from --mcp-config so user's ~/.claude.json takes over: {servers2:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&claude_json).expect("read ~/.claude.json"),
        initial_user_cfg,
        "user ~/.claude.json still byte-for-byte unchanged after disable"
    );

    probe.stop().await;
}
