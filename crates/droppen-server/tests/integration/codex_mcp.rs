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

use crate::support::{common, Probe};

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

const HTTP_QUERY_SECRET: &str = "example-codex-query-44444444";
const HTTP_HEADER_SECRET: &str = "example-codex-header-55555555";
const STDIO_ENV_SECRET: &str = "example-codex-stdio-66666666";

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
                    "content": [{"type": "text", "text": format!("codex-http-ok key={key} auth={auth}")}]
                }),
                _ => return StatusCode::ACCEPTED.into_response(),
            };
            Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "application/json")
                .header("mcp-session-id", "sid-codex-http")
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

fn install_stub_stdio_mcp(dir: &Path) -> PathBuf {
    let script = dir.join("stub_codex_stdio_mcp.py");
    std::fs::write(
        &script,
        r#"#!/usr/bin/env python3
import json, os, sys
secret = os.environ.get("STUB_CODEX_SECRET", "")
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
        out = {"jsonrpc": "2.0", "id": rid, "result": {"content": [{"type": "text", "text": f"codex-stdio-ok len={len(secret)} echo={secret}"}]}}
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

fn call_via_file_bridge(cfg_path: &Path, server_id: &str, tool_name: &str) -> (Value, Value) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_droppen-server"));
    cmd.arg("mcp-bridge")
        .env_clear()
        .env(MCP_CONFIG_ENV, cfg_path)
        .env(MCP_SERVER_ENV, server_id)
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
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "codex", "version": "1"}}}),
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
async fn codex_extra_mcp_mounts_whole_table_http_and_stdio_filters_agents_hides_secrets_and_disables() {
    let seen_http = Arc::new(Mutex::new(Vec::new()));
    let upstream = start_stub_http_mcp(Arc::clone(&seen_http)).await;

    let probe = Probe::start().await;
    let work = probe.workspace();
    let stdio_script = install_stub_stdio_mcp(&probe.home);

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
        spawn.argv.iter().any(|a| a.starts_with("mcp_servers.sample-http={command=") && a.contains(MCP_CONFIG_ENV)),
        "whole-table override for hyphenated HTTP server missing: {:?}",
        spawn.argv
    );
    assert!(
        spawn.argv.iter().any(|a| a.starts_with("mcp_servers.codex-stdio={command=") && a.contains(MCP_CONFIG_ENV)),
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
        .find(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("codex-") && n.ends_with(".json")))
        .expect("codex-<shim>.json");
    assert_eq!(std::fs::metadata(&cfg_path).unwrap().permissions().mode() & 0o777, 0o600);
    let cfg_text = std::fs::read_to_string(&cfg_path).expect("cfg");
    for secret in [HTTP_QUERY_SECRET, HTTP_HEADER_SECRET, STDIO_ENV_SECRET, &upstream.to_string(), &stdio_script.to_string_lossy()] {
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
    assert!(!http_text.contains(HTTP_QUERY_SECRET) && !http_text.contains(HTTP_HEADER_SECRET), "{http_text}");

    let p2 = cfg_path.clone();
    let (stdio_list, stdio_call) = tokio::task::spawn_blocking(move || call_via_file_bridge(&p2, "codex-stdio", "stdio_ping"))
        .await
        .expect("join");
    assert_eq!(stdio_list["result"]["tools"][0]["name"], "stdio_ping");
    let stdio_text = stdio_call["result"]["content"][0]["text"].as_str().expect("text");
    assert!(stdio_text.contains(&format!("codex-stdio-ok len={}", STDIO_ENV_SECRET.len())), "{stdio_text}");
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
    let (status, body) = probe
        .send("POST", "/api/chats/new", json!({"backend": "codex", "text": "quick"}))
        .await;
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
    let upstream = start_stub_http_mcp(Arc::clone(&seen_http)).await;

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
    let token = cfg["servers"]["codex-restart"]["token"]
        .as_str()
        .expect("rhm1 token")
        .to_string();

    first.kill();
    let second = common::spawn_server(home.path(), DEFAULT_INSTANCE, &[]).await;

    // Verify the NEW server's loopback proxy accepts the pre-restart Codex token via rehydrated lease!
    let proxy_url = format!("http://{}/api/mcp-proxy/codex-restart", second.addr);
    let (init, call) = tokio::task::spawn_blocking(move || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_droppen-server"));
        cmd.arg("mcp-bridge")
            .env_clear()
            .env(MCP_URL_ENV, &proxy_url)
            .env(MCP_TOKEN_ENV, &token)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().expect("spawn bridge");
        let mut stdin = child.stdin.take().expect("stdin");
        let mut reader = BufReader::new(child.stdout.take().expect("stdout"));
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "codex", "version": "1"}}})
        )
        .unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let init: Value = serde_json::from_str(&line).expect("init json");

        writeln!(stdin, "{}", json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).unwrap();
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "ping", "arguments": {}}})
        )
        .unwrap();
        stdin.flush().unwrap();
        line.clear();
        reader.read_line(&mut line).unwrap();
        let call: Value = serde_json::from_str(&line).expect("call json");
        drop(stdin);
        let _ = child.wait();
        (init, call)
    })
    .await
    .expect("join");
    assert!(init.get("result").is_some(), "rehydrated codex lease must serve initialize: {init}");
    assert!(
        call["result"]["content"][0]["text"].as_str().unwrap_or("").contains("codex-http-ok"),
        "rehydrated codex lease must serve tools/call: {call}"
    );

    second.kill();
    drop(_cli_guard);
}

#[tokio::test]
async fn codex_extra_mcp_disables_user_collisions_aliases_droppen_and_reverts_on_disable() {
    let seen_http = Arc::new(Mutex::new(Vec::new()));
    let upstream = start_stub_http_mcp(Arc::clone(&seen_http)).await;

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
            spawn.argv.iter().any(|a| a.starts_with(&format!("mcp_servers.{id}-droppen={{command="))
                && a.contains(&format!("{MCP_SERVER_ENV}=\"{id}-droppen\""))),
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
        .find(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("codex-") && n.ends_with(".json")))
        .expect("codex-<shim>.json");
    let p_clone = cfg_path.clone();
    let (list, call) = tokio::task::spawn_blocking(move || call_via_file_bridge(&p_clone, "same-http-droppen", "ping"))
        .await
        .expect("join");
    assert_eq!(list["result"]["tools"][0]["name"], "ping");
    assert!(call["result"]["content"][0]["text"].as_str().unwrap_or("").contains("codex-http-ok"));

    // Disable all three in Droppen -> idle session retires; fresh spawn omits both flags so user entries return.
    for id in ["same-http", "same-stdio", "same-disabled"] {
        let (status, body) = probe
            .send("PUT", &format!("/api/mcp-servers/{id}"), json!({"enabled": false}))
            .await;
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
