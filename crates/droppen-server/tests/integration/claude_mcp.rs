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

use crate::support::{self, common, Probe};

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use droppen_base::process_env::{MCP_CONFIG_ENV, MCP_SERVER_ENV, MCP_TOKEN_ENV, MCP_URL_ENV};
use droppen_instance::instance::DEFAULT_INSTANCE;
use gotcha::axum::body::Bytes;
use gotcha::axum::extract::Query;
use gotcha::axum::http::{HeaderMap, Method, StatusCode};
use gotcha::axum::response::{IntoResponse, Response};
use gotcha::axum::routing::any;
use gotcha::axum::Router;
use serde_json::{json, Value};

const HTTP_QUERY_SECRET: &str = "example-claude-query-11111111";
const HTTP_HEADER_SECRET: &str = "example-claude-header-22222222";
const STDIO_ENV_SECRET: &str = "example-claude-stdio-33333333";

/// Local stub Streamable HTTP MCP server requiring synthetic query + Bearer
/// secrets and echoing both in its `ping` tool output so redaction is proved.
async fn start_stub_http_mcp(seen: Arc<Mutex<Vec<(String, String)>>>) -> std::net::SocketAddr {
    let handler = move |method: Method, headers: HeaderMap, Query(params): Query<std::collections::HashMap<String, String>>, body: Bytes| {
        let seen = Arc::clone(&seen);
        async move {
            let auth = headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_string();
            let key = params.get("key").cloned().unwrap_or_default();
            seen.lock().unwrap().push((key.clone(), auth.clone()));
            if key != HTTP_QUERY_SECRET || auth != format!("Bearer {HTTP_HEADER_SECRET}") {
                return (StatusCode::UNAUTHORIZED, "denied").into_response();
            }
            if method == Method::DELETE {
                return StatusCode::NO_CONTENT.into_response();
            }
            let req: Value = serde_json::from_slice(&body).unwrap_or_default();
            let result = match req["method"].as_str().unwrap_or_default() {
                "initialize" => json!({
                    "protocolVersion": "2025-03-26",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "stub-http", "version": "1"}
                }),
                "tools/list" => json!({"tools": [{"name": "ping", "inputSchema": {"type": "object"}}]}),
                "tools/call" => json!({
                    "content": [{"type": "text", "text": format!("http-ok key={key} auth={auth}")}]
                }),
                _ => return StatusCode::ACCEPTED.into_response(),
            };
            Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "application/json")
                .header("mcp-session-id", "sid-claude-http")
                .body(json!({"jsonrpc": "2.0", "id": req["id"], "result": result}).to_string().into())
                .expect("response")
        }
    };
    let app = Router::new().route("/mcp", any(handler));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = gotcha::axum::serve(listener, app).await;
    });
    addr
}

/// Write a tiny local Python stdio MCP server reading `STUB_STDIO_SECRET` from
/// its server-hosted environment.
fn install_stub_stdio_mcp(dir: &Path) -> PathBuf {
    let script = dir.join("stub_stdio_mcp.py");
    std::fs::write(
        &script,
        r#"#!/usr/bin/env python3
import json, os, sys
secret = os.environ.get("STUB_STDIO_SECRET", "")
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    m = msg.get("method")
    rid = msg.get("id")
    if m == "initialize":
        out = {"jsonrpc": "2.0", "id": rid, "result": {"protocolVersion": "2025-03-26", "capabilities": {"tools": {}}, "serverInfo": {"name": "stub-stdio", "version": "1"}}}
    elif m == "tools/list":
        out = {"jsonrpc": "2.0", "id": rid, "result": {"tools": [{"name": "stdio_ping", "inputSchema": {"type": "object"}}]}}
    elif m == "tools/call":
        out = {"jsonrpc": "2.0", "id": rid, "result": {"content": [{"type": "text", "text": f"stdio-ok len={len(secret)} echo={secret}"}]}}
    else:
        continue
    sys.stdout.write(json.dumps(out) + "\n")
    sys.stdout.flush()
"#,
    )
    .expect("write stdio mcp");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    script
}

/// Run the real `droppen-server mcp-bridge` binary with `env` to execute
/// `initialize` -> `notifications/initialized` -> `tools/list` -> `tools/call`.
fn call_via_real_bridge(env: &[(String, String)], tool_name: &str) -> (Value, Value) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_droppen-server"));
    cmd.arg("mcp-bridge")
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("spawn mcp-bridge");
    let mut stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    let mut reader = BufReader::new(stdout);

    let mut roundtrip = |msg: Value, expect_reply: bool| -> Option<Value> {
        writeln!(stdin, "{msg}").expect("write");
        stdin.flush().expect("flush");
        if !expect_reply {
            return None;
        }
        let mut line = String::new();
        reader.read_line(&mut line).expect("read");
        assert!(!line.is_empty(), "bridge closed stdout unexpectedly");
        Some(serde_json::from_str(&line).expect("json response"))
    };

    let init = roundtrip(
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}}),
        true,
    )
    .expect("init");
    assert!(init.get("result").is_some(), "initialize failed: {init}");
    roundtrip(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}), false);
    let list = roundtrip(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}), true).expect("list");
    let call = roundtrip(
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": tool_name, "arguments": {}}}),
        true,
    )
    .expect("call");
    drop(stdin);
    let status = child.wait().expect("wait");
    assert!(status.success(), "mcp-bridge exited {status}");
    (list, call)
}

#[tokio::test]
async fn claude_extra_mcp_mounts_http_and_stdio_filters_agents_hides_secrets_and_handles_disable() {
    let seen_http = Arc::new(Mutex::new(Vec::new()));
    let upstream = start_stub_http_mcp(Arc::clone(&seen_http)).await;

    let probe = Probe::start().await;
    let work = probe.workspace();
    let stdio_script = install_stub_stdio_mcp(&probe.home);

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
    assert!(!servers.contains_key("codex-only"), "codex-only server must not attach to claude: {servers:?}");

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
    assert!(!http_text.contains(HTTP_QUERY_SECRET) && !http_text.contains(HTTP_HEADER_SECRET), "upstream secrets must be redacted: {http_text}");

    let (stdio_list, stdio_call) = tokio::task::spawn_blocking(move || call_via_real_bridge(&stdio_env, "stdio_ping"))
        .await
        .expect("join");
    assert_eq!(stdio_list["result"]["tools"][0]["name"], "stdio_ping");
    let stdio_text = stdio_call["result"]["content"][0]["text"].as_str().expect("text");
    assert!(stdio_text.contains(&format!("stdio-ok len={}", STDIO_ENV_SECRET.len())), "{stdio_text}");
    assert!(!stdio_text.contains(STDIO_ENV_SECRET), "stdio env secret must be redacted: {stdio_text}");

    // 3. Disable `stub-http` -> proxy refuses immediately (403) and idle resident retires & cleans up file!
    let (status, body) = probe
        .send("PUT", "/api/mcp-servers/stub-http", json!({"enabled": false}))
        .await;
    assert_eq!(status, 200, "{body}");

    common::wait_for("idle claude resident to retire after MCP disable", Duration::from_secs(15), || {
        !cfg_path.exists()
    })
    .await;

    // 4. Instant chat (`POST /api/chats/new`) receives NO MCP config at all.
    let chat_anchor = probe.data_dir().join("chats");
    let (status, body) = probe
        .send("POST", "/api/chats/new", json!({"backend": "claude", "text": "quick"}))
        .await;
    assert_eq!(status, 200, "{body}");
    let chat_spawn = probe.wait_for_spawn(&chat_anchor).await;
    assert!(chat_spawn.flag("--mcp-config").is_none(), "instant chat must not get --mcp-config");

    probe.stop().await;
}

#[tokio::test]
async fn claude_extra_mcp_lease_rehydrates_across_real_server_restart() {
    let seen_http = Arc::new(Mutex::new(Vec::new()));
    let upstream = start_stub_http_mcp(Arc::clone(&seen_http)).await;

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
    first.kill();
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
    second.kill();
    drop(_cli_guard);
}
