//! Shared local MCP test stubs (Streamable HTTP, stdio script, and real
//! `droppen-server mcp-bridge` runner) for `claude_mcp` and `codex_mcp`.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use gotcha::axum::body::Bytes;
use gotcha::axum::extract::Query;
use gotcha::axum::http::{HeaderMap, Method, StatusCode};
use gotcha::axum::response::{IntoResponse, Response};
use gotcha::axum::routing::any;
use gotcha::axum::Router;
use serde_json::{json, Value};

/// Start a local stub Streamable HTTP MCP server that requires `query_secret`
/// and `Bearer <header_secret>` and echoes both in its `ping` tool output so
/// redaction can be verified.
pub async fn start_stub_http_mcp(
    seen: Arc<Mutex<Vec<(String, String)>>>,
    query_secret: &'static str,
    header_secret: &'static str,
    tag: &'static str,
) -> std::net::SocketAddr {
    let handler = move |method: Method, headers: HeaderMap, Query(params): Query<std::collections::HashMap<String, String>>, body: Bytes| {
        let seen = Arc::clone(&seen);
        async move {
            let auth = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
            let key = params.get("key").cloned().unwrap_or_default();
            seen.lock().unwrap().push((key.clone(), auth.clone()));
            if key != query_secret || auth != format!("Bearer {header_secret}") {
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
                    "content": [{"type": "text", "text": format!("{tag} key={key} auth={auth}")}]
                }),
                _ => return StatusCode::ACCEPTED.into_response(),
            };
            Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "application/json")
                .header("mcp-session-id", format!("sid-{tag}"))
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

/// Write a local Python stdio MCP server reading `env_var` from its
/// server-hosted environment and returning `tag` in `stdio_ping`.
pub fn install_stub_stdio_mcp(dir: &Path, file_name: &str, env_var: &str, tag: &str) -> PathBuf {
    let script = dir.join(file_name);
    let body = format!(
        r#"#!/usr/bin/env python3
import json, os, sys
secret = os.environ.get("{env_var}", "")
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    m = msg.get("method")
    rid = msg.get("id")
    if m == "initialize":
        out = {{"jsonrpc": "2.0", "id": rid, "result": {{"protocolVersion": "2025-03-26", "capabilities": {{"tools": {{}}}}, "serverInfo": {{"name": "stub-stdio", "version": "1"}}}}}}
    elif m == "tools/list":
        out = {{"jsonrpc": "2.0", "id": rid, "result": {{"tools": [{{"name": "stdio_ping", "inputSchema": {{"type": "object"}}}}]}}}}
    elif m == "tools/call":
        out = {{"jsonrpc": "2.0", "id": rid, "result": {{"content": [{{"type": "text", "text": f"{tag} len={{len(secret)}} echo={{secret}}"}}]}}}}
    else:
        continue
    sys.stdout.write(json.dumps(out) + "\n")
    sys.stdout.flush()
"#
    );
    std::fs::write(&script, body).expect("write stdio mcp");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    script
}

/// Run the real `droppen-server mcp-bridge` binary with `env` to execute
/// `initialize` -> `notifications/initialized` -> `tools/list` -> `tools/call`.
pub fn call_via_real_bridge(env: &[(String, String)], tool_name: &str) -> (Value, Value) {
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
