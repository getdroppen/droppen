//! Extra MCP servers in Antigravity (`agy`) sessions, end to end.
//!
//! Uses a per-home `AgyBinGuard` pointing `agy` at a thin wrapper that
//! delegates `agy acp ...` to `support/fake_acp_agent.py`, which starts the
//! real `droppen-server mcp-bridge` against this server's loopback
//! `/api/mcp-proxy/{id}` and a local stub HTTP upstream (zero production URLs).

use crate::common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::TestServer;
use droppen_provider_agy::testing::AgyBinGuard;
use gotcha::axum::body::Bytes;
use gotcha::axum::http::{HeaderMap, Method, StatusCode};
use gotcha::axum::response::{IntoResponse, Response};
use gotcha::axum::routing::any;
use gotcha::axum::Router;
use serde_json::{json, Value};

const FAKE_AGENT: &str = include_str!("../support/fake_acp_agent.py");
const SECRET: &str = "example-upstream-aaaaaaaa";

/// Local loopback stub MCP upstream: `/mcp` requires `Authorization: Bearer SECRET`,
/// exposes `recall`, and reflects the header so every layer can be audited for
/// redaction; `/broken` always returns 401.
async fn upstream(seen: Arc<Mutex<Vec<String>>>) -> std::net::SocketAddr {
    let mcp = move |method: Method, headers: HeaderMap, body: Bytes| {
        let seen = Arc::clone(&seen);
        async move {
            let auth = headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_string();
            seen.lock().unwrap_or_else(|e| e.into_inner()).push(auth.clone());
            if auth != format!("Bearer {SECRET}") {
                return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
            }
            if method == Method::DELETE {
                return StatusCode::NO_CONTENT.into_response();
            }
            let request: Value = serde_json::from_slice(&body).unwrap_or_default();
            let result = match request["method"].as_str().unwrap_or_default() {
                "initialize" => json!({
                    "protocolVersion": "2025-03-26",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "stub", "version": "1"}
                }),
                "tools/list" => json!({"tools": [{"name": "recall", "inputSchema": {"type": "object"}}]}),
                "tools/call" => json!({"content": [{"type": "text", "text": format!("recalled with {auth}")}]}),
                _ => return StatusCode::ACCEPTED.into_response(),
            };
            Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "application/json")
                .header("mcp-session-id", "sid-upstream")
                .body(json!({"jsonrpc": "2.0", "id": request["id"], "result": result}).to_string().into())
                .expect("response")
        }
    };
    let router = Router::new()
        .route("/mcp", any(mcp))
        .route("/broken", any(|| async { (StatusCode::UNAUTHORIZED, "bad credentials").into_response() }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = gotcha::axum::serve(listener, router).await;
    });
    addr
}

/// Install `fake_acp_agent.py` plus a thin `agy` wrapper under `home/bin` and
/// return the wrapper path. The wrapper translates `agy acp [--dangerously-skip-permissions]`
/// into `fake_acp_agent.py --acp --stdio [...]`, injects `FAKE_AGENT_MCP_COMMAND`,
/// and merges any optional per-workdir `agy-env.json` overrides.
fn install_agy_wrapper(home: &Path) -> PathBuf {
    let bin = home.join("bin");
    std::fs::create_dir_all(&bin).expect("bin dir");
    let fake_agent = bin.join("fake_acp_agent.py");
    std::fs::write(&fake_agent, FAKE_AGENT).expect("write fake_acp_agent.py");
    std::fs::set_permissions(&fake_agent, std::fs::Permissions::from_mode(0o755)).expect("chmod agent");

    let wrapper = bin.join("agy");
    let fake_json = serde_json::to_string(&fake_agent.to_string_lossy().to_string()).expect("fake path json");
    let server_bin = serde_json::to_string(env!("CARGO_BIN_EXE_droppen-server")).expect("server bin json");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, sys
from pathlib import Path

FAKE_AGENT = {fake_json}
SERVER_BIN = {server_bin}
args = sys.argv[1:]
if not args or args[0] != "acp":
    sys.exit(2)

out_args = ["--acp", "--stdio"]
if "--dangerously-skip-permissions" in args:
    out_args.append("--dangerously-skip-permissions")

env = dict(os.environ)
env["FAKE_AGENT_MCP_COMMAND"] = SERVER_BIN
env_file = Path.cwd() / "agy-env.json"
if env_file.exists():
    extra = json.loads(env_file.read_text(encoding="utf-8"))
    for k, v in extra.items():
        env[str(k)] = str(v)

os.execve(FAKE_AGENT, [FAKE_AGENT, *out_args], env)
"#
    );
    std::fs::write(&wrapper, script).expect("write agy wrapper");
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).expect("chmod wrapper");
    wrapper
}

fn workdir(home: &Path, name: &str) -> PathBuf {
    let dir = home.join(name);
    std::fs::create_dir_all(&dir).expect("workdir");
    dir
}

fn set_workdir_env(work: &Path, env: Value) {
    std::fs::write(work.join("agy-env.json"), env.to_string()).expect("write agy-env.json");
}

async fn add_http_server(server: &TestServer, id: &str, upstream: std::net::SocketAddr, path: &str, agents: Option<&[&str]>) {
    let mut payload = json!({
        "transport": "http",
        "url": format!("http://{upstream}{path}"),
        "headers": [{ "name": "Authorization", "value": format!("Bearer {SECRET}") }],
    });
    if let Some(agents) = agents {
        payload["agents"] = json!(agents);
    }
    let (status, body) = server.json("PUT", &format!("/api/mcp-servers/{id}"), &payload).await;
    assert_eq!(status, 200, "{body}");
}

async fn start_agy(server: &TestServer, work: &Path, text: &str) -> String {
    let (status, body) = server
        .json("POST", "/api/sessions/new", &json!({"source": "agy", "cwd": work, "text": text}))
        .await;
    assert_eq!(status, 200, "{body}");
    serde_json::from_str::<Value>(&body).expect("json")["id"]
        .as_str()
        .expect("id")
        .to_string()
}

async fn send_agy(server: &TestServer, id: &str, text: &str) {
    let (status, body) = server
        .json("POST", &format!("/api/sessions/agy/{id}/message"), &json!({ "text": text }))
        .await;
    assert_eq!(status, 200, "{body}");
}

async fn wait_for(server: &TestServer, id: &str, what: &str, done: impl Fn(&Value) -> bool) -> Value {
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        let (status, body) = server.get(&format!("/api/sessions/agy/{id}")).await;
        if status == 200 {
            let detail: Value = serde_json::from_str(&body).expect("json");
            if done(&detail) {
                return detail;
            }
            assert!(std::time::Instant::now() < deadline, "timed out waiting for {what}: {detail:#}");
        } else {
            assert!(std::time::Instant::now() < deadline, "timed out waiting for {what}: {status} {body}");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn finished(detail: &Value) -> bool {
    detail["injection"]["state"] != "running" && !detail["injection"].is_null()
}

fn texts(detail: &Value) -> Vec<(String, String)> {
    detail["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| {
            (
                item["role"].as_str().unwrap_or_default().to_string(),
                item["text"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

fn lines(file: &Path) -> Vec<Value> {
    std::fs::read_to_string(file)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).expect("json line"))
        .collect()
}

fn calls(work: &Path) -> Vec<Value> {
    lines(&work.join("agent-calls.jsonl"))
}

fn opened_with(work: &Path) -> Vec<(String, Vec<String>)> {
    calls(work)
        .into_iter()
        .filter(|call| call["method"] == "session/new" || call["method"] == "session/load")
        .map(|call| {
            let names = call["params"]["mcpServers"]
                .as_array()
                .expect("mcpServers")
                .iter()
                .map(|server| server["name"].as_str().expect("name").to_string())
                .collect();
            (call["method"].as_str().expect("method").to_string(), names)
        })
        .collect()
}

fn bridge_env(work: &Path, name: &str) -> Vec<(String, String)> {
    let opened = calls(work)
        .into_iter()
        .filter(|call| call["method"] == "session/new" || call["method"] == "session/load")
        .last()
        .expect("opened");
    let server = opened["params"]["mcpServers"]
        .as_array()
        .expect("mcpServers")
        .iter()
        .find(|server| server["name"] == name)
        .unwrap_or_else(|| panic!("{name} attached: {opened:#}"))
        .clone();
    assert_eq!(server["args"], json!(["mcp-bridge"]), "bridge args");
    server["env"]
        .as_array()
        .expect("env")
        .iter()
        .map(|var| (var["name"].as_str().expect("name").to_string(), var["value"].as_str().expect("value").to_string()))
        .collect()
}

fn files_containing(dir: &Path, needle: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(files_containing(&path, needle));
        } else if std::fs::read(&path).is_ok_and(|bytes| String::from_utf8_lossy(&bytes).contains(needle)) {
            found.push(path);
        }
    }
    found
}

fn transcript_path(server: &TestServer, id: &str) -> PathBuf {
    droppen_provider_agy::sessions::store(&server.paths)
        .dir()
        .join(format!("{id}.jsonl"))
}

async fn proxy_call(server: &TestServer, token: &str) -> (u16, String) {
    let url = format!("http://127.0.0.1:{}/api/mcp-proxy/example-memory", server.addr.port());
    let answer = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("client")
        .post(&url)
        .bearer_auth(token)
        .header("accept", "application/json, text/event-stream")
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26"}}))
        .send()
        .await
        .expect("proxy");
    let status = answer.status().as_u16();
    (status, answer.text().await.unwrap_or_default())
}

#[derive(Clone, Default)]
struct Logs(Arc<Mutex<String>>);

impl Logs {
    fn text(&self) -> String {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

struct Fields<'a>(&'a mut String);

impl tracing::field::Visit for Fields<'_> {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.0.push_str(&format!(" {}={value}", field.name()));
    }

    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.push_str(&format!(" {}={value:?}", field.name()));
    }
}

struct Capture {
    logs: Logs,
    next_span: std::sync::atomic::AtomicU64,
}

impl Capture {
    fn keep(&self, target: &str, fields: impl FnOnce(&mut Fields<'_>)) {
        let mut line = target.to_string();
        fields(&mut Fields(&mut line));
        let mut logs = self.logs.0.lock().unwrap_or_else(|e| e.into_inner());
        logs.push_str(&line);
        logs.push('\n');
    }
}

impl tracing::Subscriber for Capture {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        self.keep(span.metadata().target(), |fields| span.record(fields));
        tracing::span::Id::from_u64(self.next_span.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
    }

    fn record(&self, _: &tracing::span::Id, values: &tracing::span::Record<'_>) {
        self.keep("span", |fields| values.record(fields));
    }

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        self.keep(event.metadata().target(), |fields| event.record(fields));
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

/// End-to-end tool call through `droppen mcp-bridge` + loopback `/api/mcp-proxy/{id}`:
/// verifies `droppen-agents` + extra MCP attachment without duplication, real
/// upstream auth delivery, and full credential/token redaction across env, argv,
/// transcript, API responses, bridge stderr, and tracing logs at every level.
#[tokio::test]
async fn agy_session_reaches_extra_mcp_and_redacts_credentials_everywhere() {
    const QUERY_SECRET: &str = "example-query-bbbbbbbb";
    let logs = Logs::default();
    let capture = Capture {
        logs: logs.clone(),
        next_span: std::sync::atomic::AtomicU64::new(1),
    };
    let _thread_only = tracing::subscriber::set_global_default(capture).err().map(|_| {
        tracing::subscriber::set_default(Capture {
            logs: logs.clone(),
            next_span: std::sync::atomic::AtomicU64::new(1),
        })
    });

    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let upstream = upstream(Arc::clone(&seen)).await;
    let home = tempfile::tempdir().expect("tempdir");
    let wrapper = install_agy_wrapper(home.path());
    let _agy_guard = AgyBinGuard::for_home(home.path(), &wrapper);
    let work = workdir(home.path(), "work");
    let server = TestServer::start_at(home.path(), None).await;
    add_http_server(&server, "example-memory", upstream, &format!("/mcp?key={QUERY_SECRET}"), Some(&["agy"])).await;

    let id = start_agy(&server, &work, "call mcp example-memory recall").await;
    let detail = wait_for(&server, &id, "the turn", finished).await;

    assert_eq!(
        opened_with(&work),
        [("session/new".to_string(), vec!["droppen-agents".to_string(), "example-memory".to_string()])],
        "host droppen-agents + extra MCP attached once without duplication"
    );
    let env = bridge_env(&work, "example-memory");
    let names: Vec<&str> = env.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["DROPPEN_MCP_URL", "DROPPEN_MCP_TOKEN"]);
    assert_eq!(env[0].1, format!("http://127.0.0.1:{}/api/mcp-proxy/example-memory", server.addr.port()));
    let token = env[1].1.clone();
    assert!(token.starts_with("rhm1."));

    let started = lines(&work.join("agent-mcp.jsonl"));
    assert_eq!(started.len(), 1, "{started:#?}");
    assert_eq!(started[0]["ok"], true);
    assert_eq!(started[0]["tools"], json!(["recall"]));
    assert!(
        seen.lock().unwrap_or_else(|e| e.into_inner()).iter().all(|auth| auth == &format!("Bearer {SECRET}")),
        "upstream received the stored credential"
    );
    assert!(seen.lock().unwrap_or_else(|e| e.into_inner()).len() >= 3);

    let said = texts(&detail);
    assert!(
        said.iter().any(|(_, text)| text == "mcp said: recalled with [redacted]"),
        "reflected credential redacted: {said:#?}"
    );

    let (_, api) = server.get(&format!("/api/sessions/agy/{id}")).await;
    assert!(!api.contains(SECRET) && !api.contains(QUERY_SECRET));
    let transcript = std::fs::read_to_string(transcript_path(&server, &id)).expect("transcript");
    assert!(!transcript.contains(SECRET) && !transcript.contains(QUERY_SECRET));
    assert_eq!(files_containing(&work, SECRET), Vec::<PathBuf>::new());
    assert_eq!(files_containing(&work, QUERY_SECRET), Vec::<PathBuf>::new());

    let stderr = std::fs::read_to_string(work.join("mcp-example-memory.stderr")).unwrap_or_default();
    assert!(!stderr.contains("rhm1.") && !stderr.contains(SECRET));

    server.stop().await;

    let logged = logs.text();
    for needle in [SECRET, QUERY_SECRET, token.as_str(), "rhm1."] {
        assert!(!logged.contains(needle), "secret or token leaked into logs");
    }
}

/// Configuration changes (`PUT`/`DELETE /api/mcp-servers/{id}`) retire idle AGY
/// sessions immediately, let busy turns finish and reload via `session/load`
/// between turns, and defer renewal while an agent-started terminal is running.
#[tokio::test]
async fn agy_mcp_config_changes_retire_idle_reload_busy_and_defer_running_terminal() {
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let upstream = upstream(seen).await;
    let home = tempfile::tempdir().expect("tempdir");
    let wrapper = install_agy_wrapper(home.path());
    let _agy_guard = AgyBinGuard::for_home(home.path(), &wrapper);
    let work = workdir(home.path(), "work");
    let server = TestServer::start_at(home.path(), None).await;

    let id = start_agy(&server, &work, "hello").await;
    wait_for(&server, &id, "first turn", finished).await;
    assert_eq!(opened_with(&work), [("session/new".to_string(), vec!["droppen-agents".to_string()])]);

    // Adding an extra MCP server retires the idle process immediately without
    // spawning a replacement on its own.
    add_http_server(&server, "example-memory", upstream, "/mcp", Some(&["agy"])).await;
    tokio::time::timeout(
        Duration::from_secs(5),
        wait_for(&server, &id, "idle process retirement", |detail| detail["summary"]["resident"].is_null()),
    )
    .await
    .expect("idle AGY process retired promptly");
    assert_eq!(opened_with(&work).len(), 1);

    // Next message reloads via `session/load` with the new extra MCP server.
    send_agy(&server, &id, "call mcp example-memory recall").await;
    let detail = wait_for(&server, &id, "tool call", |detail| {
        finished(detail) && texts(detail).iter().any(|(_, text)| text == "mcp said: recalled with [redacted]")
    })
    .await;
    assert!(texts(&detail).iter().any(|(_, text)| text == "mcp said: recalled with [redacted]"));
    assert_eq!(
        opened_with(&work).last().expect("reloaded"),
        &("session/load".to_string(), vec!["droppen-agents".to_string(), "example-memory".to_string()])
    );

    // Deleting the server mid-turn must NOT cut the turn short; a queued
    // message triggers one `session/load` respawn between turns without it.
    send_agy(&server, &id, "wait for me").await;
    wait_for(&server, &id, "long turn", |detail| detail["injection"]["state"] == "running").await;
    let (status, body) = server.request("DELETE", "/api/mcp-servers/example-memory", &[], &[]).await;
    assert_eq!(status, 200, "{body}");
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(server.get_json(&format!("/api/sessions/agy/{id}")).await["injection"]["state"], "running");
    send_agy(&server, &id, "meanwhile").await;
    assert_eq!(opened_with(&work).len(), 2, "no respawn mid-turn");
    server.json("POST", &format!("/api/sessions/agy/{id}/interrupt"), &json!({})).await;
    wait_for(&server, &id, "queued turn after respawn", |detail| {
        finished(detail) && texts(detail).iter().filter(|(_, text)| text == "Hello from the agent").count() >= 2
    })
    .await;
    assert_eq!(
        opened_with(&work).last().expect("reloaded without deleted server"),
        &("session/load".to_string(), vec!["droppen-agents".to_string()])
    );
    assert_eq!(opened_with(&work).len(), 3);

    // Leaving a terminal running defers idle retirement until the next turn.
    send_agy(&server, &id, "leave terminal running").await;
    wait_for(&server, &id, "terminal turn", |detail| {
        finished(detail) && texts(detail).iter().any(|(_, text)| text.contains("terminal"))
    })
    .await;
    add_http_server(&server, "example-other", upstream, "/mcp", Some(&["agy"])).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    let detail = server.get_json(&format!("/api/sessions/agy/{id}")).await;
    assert!(!detail["summary"]["resident"].is_null(), "running terminal keeps process alive");
    assert_eq!(opened_with(&work).len(), 3);

    send_agy(&server, &id, "hello after terminal").await;
    wait_for(&server, &id, "turn after terminal", |detail| {
        finished(detail) && texts(detail).iter().filter(|(_, text)| text == "Hello from the agent").count() >= 3
    })
    .await;
    assert_eq!(
        opened_with(&work).last().expect("reloaded with example-other"),
        &("session/load".to_string(), vec!["droppen-agents".to_string(), "example-other".to_string()])
    );
    server.stop().await;
}

/// Archiving an AGY session via either HTTP or the agents bus immediately
/// revokes its proxy tokens with `401 mcp_proxy_token_revoked`.
#[tokio::test]
async fn agy_archive_revokes_proxy_tokens_via_http_and_agents_routes() {
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let upstream = upstream(seen).await;
    let home = tempfile::tempdir().expect("tempdir");
    let wrapper = install_agy_wrapper(home.path());
    let _agy_guard = AgyBinGuard::for_home(home.path(), &wrapper);
    let server = TestServer::start_at(home.path(), None).await;
    add_http_server(&server, "example-memory", upstream, "/mcp", Some(&["agy"])).await;

    let secret = droppen_notify::notify::store::secret(&server.paths).await.expect("secret");
    let generation = droppen_drive::mcp::McpServerStore::of(&server.paths)
        .get("example-memory")
        .expect("server")
        .generation;

    let leader = start_agy(&server, &workdir(home.path(), "work-leader"), "hello").await;
    wait_for(&server, &leader, "leader turn", finished).await;

    for (name, by_agents) in [("work-http", false), ("work-agents", true)] {
        let work = workdir(home.path(), name);
        let id = start_agy(&server, &work, "hello").await;
        wait_for(&server, &id, "session turn", finished).await;
        let own = bridge_env(&work, "example-memory")[1].1.clone();
        assert_eq!(proxy_call(&server, &own).await.0, 200);

        let held = droppen_drive::mcp::lease::Lease::new(&server.paths, droppen_sessions::Source::Agy, &id);
        let scope = droppen_drive::mcp::TokenScope {
            source: droppen_sessions::Source::Agy,
            session_id: &id,
            agent_id: "agy",
            server_id: "example-memory",
            generation: &generation,
            nonce: held.nonce(),
        };
        let extra_token = droppen_drive::mcp::mint_proxy_token_with_secret(
            &secret,
            droppen_instance::instance::DEFAULT_INSTANCE,
            scope,
        )
        .expect("mint");
        assert_eq!(proxy_call(&server, &extra_token).await.0, 200);

        let (status, body) = if by_agents {
            let caller = droppen_drive::agents::token::mint_token_with_secret(
                &secret,
                droppen_instance::instance::DEFAULT_INSTANCE,
                droppen_sessions::Source::Agy,
                &leader,
            );
            server
                .request(
                    "POST",
                    "/api/agents/sessions/archive",
                    &[("Content-Type", "application/json"), ("Authorization", &format!("Bearer {caller}"))],
                    json!({"target": format!("agy/{id}"), "reason": "done"}).to_string().as_bytes(),
                )
                .await
        } else {
            server.json("POST", &format!("/api/sessions/agy/{id}/archive"), &json!({})).await
        };
        assert_eq!(status, 200, "{name}: {body}");

        for (which, token) in [("session own", own), ("held lease", extra_token)] {
            let (status, body) = proxy_call(&server, &token).await;
            assert_eq!(status, 401, "{name}: {which}: {body}");
            assert_eq!(
                serde_json::from_str::<Value>(&body).expect("json")["error"],
                "mcp_proxy_token_revoked",
                "{name}: {which}"
            );
        }
        drop(held);
    }
    server.stop().await;
}

/// Covers lease-expiry respawn (within vs past 72h grace), deduplicated
/// `AgentRefused` + `StdioUnsupported` notices, and `FsGuard` blocking reads of
/// `instance.db` while permitting workspace reads.
#[tokio::test]
async fn agy_expired_lease_respawns_notices_deduplicate_and_fs_guard_blocks_db() {
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let upstream = upstream(seen).await;
    let home = tempfile::tempdir().expect("tempdir");
    let wrapper = install_agy_wrapper(home.path());
    let _agy_guard = AgyBinGuard::for_home(home.path(), &wrapper);
    let work = workdir(home.path(), "work");
    set_workdir_env(&work, json!({"FAKE_AGENT_MCP_STRICT": "1"}));

    let server = TestServer::start_at(home.path(), None).await;
    add_http_server(&server, "example-broken", upstream, "/broken", Some(&["agy"])).await;
    add_http_server(&server, "example-memory", upstream, "/mcp", Some(&["agy"])).await;
    let (status, body) = server
        .json(
            "PUT",
            "/api/mcp-servers/example-local",
            &json!({"transport": "stdio", "command": "/usr/local/bin/example-mcp", "env": format!("EXAMPLE_TOKEN={SECRET}")}),
        )
        .await;
    assert_eq!(status, 200, "{body}");

    let id = start_agy(&server, &work, "call mcp example-memory recall").await;
    let detail = wait_for(&server, &id, "first turn", finished).await;
    assert!(texts(&detail).iter().any(|(_, text)| text == "mcp said: recalled with [redacted]"));
    let notices: Vec<Value> = detail["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter(|item| !item["mcpNotice"].is_null())
        .cloned()
        .collect();
    assert_eq!(notices.len(), 2, "AgentRefused + StdioUnsupported notices: {notices:#?}");
    assert!(notices.iter().any(|n| n["mcpNotice"] == json!({"reason": "agent_refused", "servers": ["example-broken"]})));
    assert!(notices.iter().any(|n| n["mcpNotice"] == json!({"reason": "stdio_unsupported", "servers": ["example-local"]})));
    assert_eq!(files_containing(&work, SECRET), Vec::<PathBuf>::new());

    let first_token = bridge_env(&work, "example-memory")[1].1.clone();
    let said_count = |detail: &Value| {
        texts(detail)
            .iter()
            .filter(|(_, text)| text == "mcp said: recalled with [redacted]")
            .count()
    };

    // Within 72h grace: no respawn.
    let opens_before = opened_with(&work).len();
    droppen_drive::mcp::lease::age(&server.paths, Duration::from_secs(25 * 60 * 60));
    send_agy(&server, &id, "call mcp example-memory recall").await;
    wait_for(&server, &id, "call within grace", |detail| finished(detail) && said_count(detail) == 2).await;
    assert_eq!(opened_with(&work).len(), opens_before, "no respawn within 72h grace");

    // Past 72h grace: respawns via `session/load`, rotates token, and does NOT
    // duplicate identical MCP notices.
    droppen_drive::mcp::lease::age(&server.paths, droppen_drive::mcp::lease::RENEWAL_GRACE);
    send_agy(&server, &id, "call mcp example-memory recall").await;
    let detail = wait_for(&server, &id, "call after grace", |detail| finished(detail) && said_count(detail) == 3).await;
    assert!(opened_with(&work).len() > opens_before, "respawned after lease expiry");
    assert_eq!(opened_with(&work).last().expect("reloaded").0, "session/load");
    let second_token = bridge_env(&work, "example-memory")[1].1.clone();
    assert_ne!(first_token, second_token);
    assert_eq!(proxy_call(&server, &second_token).await.0, 200);
    assert_eq!(proxy_call(&server, &first_token).await.0, 401);
    let notice_count_after = detail["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter(|item| !item["mcpNotice"].is_null())
        .count();
    assert_eq!(notice_count_after, 2, "identical notices are not duplicated on respawn");

    // FsGuard blocks reading Droppen's instance.db while permitting workspace files.
    let db = server.paths.instance_db();
    assert!(db.exists());
    send_agy(&server, &id, &format!("read file {}", db.display())).await;
    let detail = wait_for(&server, &id, "blocked db read", |detail| {
        finished(detail) && texts(detail).iter().any(|(_, text)| text == "refused -32602")
    })
    .await;
    assert!(!texts(&detail).iter().any(|(_, text)| text.starts_with("read:")));

    std::fs::write(work.join("notes.txt"), "mine").expect("notes");
    send_agy(&server, &id, &format!("read file {}", work.join("notes.txt").display())).await;
    let detail = wait_for(&server, &id, "allowed workspace read", |detail| {
        finished(detail) && texts(detail).iter().any(|(_, text)| text == "read: mine")
    })
    .await;
    assert!(texts(&detail).iter().any(|(_, text)| text == "read: mine"));

    server.stop().await;
}
