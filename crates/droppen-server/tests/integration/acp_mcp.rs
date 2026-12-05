//! Extra MCP servers in ACP sessions, end to end.
//!
//! The stand-in ACP agent (`support/fake_acp_agent.py`) starts the
//! `droppen-server mcp-bridge` its session is opened with for each extra MCP
//! server, and the bridge reaches a stub upstream through this server's
//! loopback proxy. The upstream wants a credential only this server holds,
//! and echoes it back when its tool is called, so every place the agent can
//! see is checked for it.

use crate::common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::TestServer;
use gotcha::axum::body::Bytes;
use gotcha::axum::http::{HeaderMap, Method, StatusCode};
use gotcha::axum::response::{IntoResponse, Response};
use gotcha::axum::routing::any;
use gotcha::axum::Router;
use serde_json::{json, Value};

const FAKE_AGENT: &str = include_str!("../support/fake_acp_agent.py");
/// What the upstream wants, and what must never reach the agent.
const SECRET: &str = "example-upstream-aaaaaaaa";

/// The stub upstream: `/mcp` wants `Authorization: Bearer SECRET`, offers the
/// tool `recall`, and echoes the credential it was sent when it is called;
/// `/broken` refuses everything. The authorizations it was sent go to `seen`.
async fn upstream(seen: Arc<Mutex<Vec<String>>>) -> std::net::SocketAddr {
    let mcp = move |method: Method, headers: HeaderMap, body: Bytes| {
        let seen = Arc::clone(&seen);
        async move {
            let auth = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
            seen.lock().unwrap().push(auth.clone());
            if auth != format!("Bearer {SECRET}") {
                return (StatusCode::UNAUTHORIZED, "who are you").into_response();
            }
            if method == Method::DELETE {
                return StatusCode::NO_CONTENT.into_response();
            }
            let request: Value = serde_json::from_slice(&body).unwrap_or_default();
            let result = match request["method"].as_str().unwrap_or_default() {
                "initialize" => json!({"protocolVersion": "2025-03-26", "capabilities": {"tools": {}}, "serverInfo": {"name": "stub", "version": "1"}}),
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

/// The stand-in, written into `home` and made executable.
fn install_fake(home: &Path) -> PathBuf {
    let bin = home.join("bin");
    std::fs::create_dir_all(&bin).expect("bin dir");
    let path = bin.join("fake-agent");
    std::fs::write(&path, FAKE_AGENT).expect("fake agent");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    path
}

/// The stand-in as the agent `id`, starting the real bridge for its MCP
/// servers, with the variables `more`.
async fn configure(server: &TestServer, id: &str, program: &Path, more: &str) {
    let env = format!("FAKE_AGENT_MCP_COMMAND={}\n{more}", env!("CARGO_BIN_EXE_droppen-server"));
    let (status, body) = server
        .json(
            "PUT",
            &format!("/api/acp/agents/{id}"),
            &json!({"command": program.to_string_lossy(), "args": ["--acp", "--stdio"], "env": env}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
}

/// An extra MCP server `id` at `path` of the upstream, holding the credential.
async fn add_server(server: &TestServer, id: &str, upstream: std::net::SocketAddr, path: &str) {
    let (status, body) = server
        .json(
            "PUT",
            &format!("/api/mcp-servers/{id}"),
            &json!({
                "transport": "http",
                "url": format!("http://{upstream}{path}"),
                "headers": [{ "name": "Authorization", "value": format!("Bearer {SECRET}") }],
            }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
}

fn workdir(home: &Path, name: &str) -> PathBuf {
    let dir = home.join(name);
    std::fs::create_dir_all(&dir).expect("workdir");
    dir
}

async fn start(server: &TestServer, agent: &str, workdir: &Path, text: &str) -> String {
    let (status, body) = server
        .json("POST", "/api/sessions/new", &json!({"source": "acp", "acpAgent": agent, "cwd": workdir, "text": text}))
        .await;
    assert_eq!(status, 200, "{body}");
    serde_json::from_str::<Value>(&body).expect("json")["id"].as_str().expect("id").to_string()
}

async fn send(server: &TestServer, id: &str, text: &str) {
    let (status, body) = server.json("POST", &format!("/api/sessions/acp/{id}/message"), &json!({ "text": text })).await;
    assert_eq!(status, 200, "{body}");
}

async fn wait_for(server: &TestServer, id: &str, what: &str, done: impl Fn(&Value) -> bool) -> Value {
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        let (status, body) = server.get(&format!("/api/sessions/acp/{id}")).await;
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

/// Each item of the session's transcript: who says it, and what.
fn texts(detail: &Value) -> Vec<(String, String)> {
    detail["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| (item["role"].as_str().unwrap_or_default().to_string(), item["text"].as_str().unwrap_or_default().to_string()))
        .collect()
}

/// The session's notice about the extra MCP servers it runs without.
fn mcp_notice(detail: &Value) -> String {
    let said = texts(detail);
    said.iter()
        .find(|(role, text)| role == "system" && text.contains("extra MCP"))
        .map(|(_, text)| text.clone())
        .unwrap_or_else(|| panic!("a notice: {said:#?}"))
}

fn lines(file: &Path) -> Vec<Value> {
    std::fs::read_to_string(file)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).expect("json line"))
        .collect()
}

/// What the stand-in in `workdir` was sent, in order.
fn calls(workdir: &Path) -> Vec<Value> {
    lines(&workdir.join("agent-calls.jsonl"))
}

/// The MCP server names each `session/new` and `session/load` carried.
fn opened_with(workdir: &Path) -> Vec<(String, Vec<String>)> {
    calls(workdir)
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

/// The `env` the last `session/new` or `session/load` gave the server `name`.
fn bridge_env(workdir: &Path, name: &str) -> Vec<(String, String)> {
    let opened = calls(workdir)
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
    assert_eq!(server["args"], json!(["mcp-bridge"]), "the bridge's whole command line");
    server["env"]
        .as_array()
        .expect("env")
        .iter()
        .map(|var| (var["name"].as_str().expect("name").to_string(), var["value"].as_str().expect("value").to_string()))
        .collect()
}

/// Every file under `dir` that contains `needle`.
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

/// The session's transcript file.
fn transcript(server: &TestServer, agent: &str, id: &str) -> PathBuf {
    droppen_provider_acp::sessions::AcpTranscripts::of(&server.paths)
        .dir()
        .join(agent)
        .join(format!("{id}.jsonl"))
}

/// A session reaches an extra MCP server through its bridge: the server is
/// in `session/new` as `droppen-server mcp-bridge` with a loopback address and
/// a token, the agent lists and calls its tool, the upstream gets the stored
/// credential, and the credential is nowhere the agent can see: not in what
/// it was sent, its environment, the bridge's output, the transcript, or the
/// session as the API shows it.
#[tokio::test]
async fn an_acp_session_reaches_an_extra_mcp_server_and_never_sees_its_credential() {
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let upstream = upstream(Arc::clone(&seen)).await;
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake(home.path());
    let work = workdir(home.path(), "work");
    let server = TestServer::start_at(home.path(), None).await;
    configure(&server, "fake", &program, "").await;
    add_server(&server, "example-memory", upstream, "/mcp").await;

    let id = start(&server, "fake", &work, "call mcp example-memory recall").await;
    let detail = wait_for(&server, &id, "the turn", finished).await;

    assert_eq!(opened_with(&work), [("session/new".to_string(), vec!["droppen-agents".to_string(), "example-memory".to_string()])]);
    let env = bridge_env(&work, "example-memory");
    let names: Vec<&str> = env.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["DROPPEN_MCP_URL", "DROPPEN_MCP_TOKEN"], "nothing else goes to the bridge");
    assert_eq!(env[0].1, format!("http://127.0.0.1:{}/api/mcp-proxy/example-memory", server.addr.port()));
    assert!(env[1].1.starts_with("rhm1."));

    let started = lines(&work.join("agent-mcp.jsonl"));
    assert_eq!(started.len(), 1, "{started:#?}");
    assert_eq!(started[0]["ok"], true, "{started:#?}");
    assert_eq!(started[0]["tools"], json!(["recall"]));
    assert!(seen.lock().unwrap().iter().all(|auth| auth == &format!("Bearer {SECRET}")), "the upstream gets the stored credential");
    assert!(seen.lock().unwrap().len() >= 3, "initialize, tools/list and tools/call reached it");

    let said = texts(&detail);
    assert!(
        said.iter().any(|(_, text)| text == "mcp said: recalled with [redacted]"),
        "the reflected credential is redacted on its way back: {said:#?}"
    );

    let (_, api) = server.get(&format!("/api/sessions/acp/{id}")).await;
    assert!(!api.contains(SECRET), "the session as the API shows it");
    assert!(!std::fs::read_to_string(transcript(&server, "fake", &id)).expect("transcript").contains(SECRET));
    assert_eq!(files_containing(&work, SECRET), Vec::<PathBuf>::new(), "the agent's calls, stdin, environment and the bridge's output");
    assert!(work.join("mcp-example-memory.stderr").exists());
    server.stop().await;
}

/// Adding, disabling or narrowing an extra MCP server renews the sessions it
/// concerns: an idle one's process ends, and its next message reopens it with
/// the servers as they are now. A busy one finishes its turn first. A new URL
/// renews nothing: the proxy reads it on every request.
#[tokio::test]
async fn changing_the_servers_renews_idle_sessions_and_lets_busy_ones_finish() {
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let upstream = upstream(seen).await;
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake(home.path());
    let work = workdir(home.path(), "work");
    let server = TestServer::start_at(home.path(), None).await;
    configure(&server, "fake", &program, "").await;

    let id = start(&server, "fake", &work, "hello").await;
    wait_for(&server, &id, "the first turn", finished).await;
    assert_eq!(opened_with(&work), [("session/new".to_string(), vec!["droppen-agents".to_string()])]);

    // A new server: the idle process ends, and the next message reloads the
    // session with it.
    add_server(&server, "example-memory", upstream, "/mcp").await;
    send(&server, &id, "call mcp example-memory recall").await;
    let detail = wait_for(&server, &id, "the call", |detail| {
        finished(detail) && texts(detail).iter().any(|(_, text)| text.starts_with("mcp said:"))
    })
    .await;
    assert!(texts(&detail).iter().any(|(_, text)| text == "mcp said: recalled with [redacted]"));
    assert_eq!(opened_with(&work).last().expect("reloaded"), &("session/load".to_string(), vec!["droppen-agents".to_string(), "example-memory".to_string()]));
    let loads = |work: &Path| opened_with(work).len();
    assert_eq!(loads(&work), 2);

    // A new URL for it: the same process goes on.
    let (status, body) = server
        .json("PUT", "/api/mcp-servers/example-memory", &json!({"url": format!("http://{upstream}/mcp?v=2")}))
        .await;
    assert_eq!(status, 200, "{body}");
    send(&server, &id, "call mcp example-memory recall").await;
    wait_for(&server, &id, "the second call", |detail| {
        finished(detail) && texts(detail).iter().filter(|(_, text)| text.starts_with("mcp said:")).count() == 2
    })
    .await;
    assert_eq!(loads(&work), 2, "no reload for a new URL");

    // Disabled while a turn runs (r1 M4): the turn is not cut short, a
    // message sent meanwhile is taken, not refused, and the process is
    // started anew between the two, its session reloaded without the server.
    send(&server, &id, "wait for me").await;
    wait_for(&server, &id, "the long turn", |detail| detail["injection"]["state"] == "running").await;
    let (status, body) = server.json("PUT", "/api/mcp-servers/example-memory", &json!({"enabled": false})).await;
    assert_eq!(status, 200, "{body}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(server.get_json(&format!("/api/sessions/acp/{id}")).await["injection"]["state"], "running", "not cut short");
    send(&server, &id, "meanwhile").await;
    assert_eq!(loads(&work), 2, "nothing restarts during the turn");
    server.json("POST", &format!("/api/sessions/acp/{id}/interrupt"), &json!({})).await;
    wait_for(&server, &id, "the message sent meanwhile", |detail| {
        finished(detail) && texts(detail).iter().filter(|(_, text)| text == "Hello from the agent").count() >= 2
    })
    .await;
    assert_eq!(opened_with(&work).last().expect("reloaded"), &("session/load".to_string(), vec!["droppen-agents".to_string()]));
    assert_eq!(loads(&work), 3, "started anew once, between the turns");
    // r2 R15: a restart for the extra MCP servers alone says nothing of Turbo.
    let detail = server.get_json(&format!("/api/sessions/acp/{id}")).await;
    assert!(!texts(&detail).iter().any(|(_, text)| text.starts_with("Turbo")), "{:#?}", texts(&detail));
    server.stop().await;
}

/// r2 N3: a change of the extra MCP servers does not end an idle session
/// whose agent left a terminal running (a dev server, a watcher): its
/// process goes on, and is started anew only before its next turn.
#[tokio::test]
async fn a_change_leaves_a_running_terminal_alone_until_the_next_turn() {
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let upstream = upstream(seen).await;
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake(home.path());
    let work = workdir(home.path(), "work");
    let server = TestServer::start_at(home.path(), None).await;
    configure(&server, "fake", &program, "").await;
    add_server(&server, "example-memory", upstream, "/mcp").await;
    let id = start(&server, "fake", &work, "leave terminal running").await;
    wait_for(&server, &id, "the turn", finished).await;
    assert_eq!(opened_with(&work).len(), 1);

    add_server(&server, "example-other", upstream, "/mcp").await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    let detail = server.get_json(&format!("/api/sessions/acp/{id}")).await;
    assert!(!detail["summary"]["resident"].is_null(), "the process with the terminal goes on: {detail:#}");
    assert_eq!(opened_with(&work).len(), 1);

    send(&server, &id, "hello").await;
    wait_for(&server, &id, "the next turn", |detail| finished(detail) && texts(detail).iter().any(|(_, text)| text == "Hello from the agent")).await;
    let all = vec!["droppen-agents".to_string(), "example-memory".to_string(), "example-other".to_string()];
    assert_eq!(opened_with(&work), [("session/new".to_string(), all[..2].to_vec()), ("session/load".to_string(), all)], "started anew before it");
    server.stop().await;
}

/// r3 L-c, L-d (S9): a change of the servers ends an idle session's process
/// at once, as an idle exit does, and keeps its Turbo: the composer still
/// shows it while no process runs, the next message starts the agent in
/// Turbo again with the servers, and nothing says Turbo went off or on.
#[tokio::test]
async fn a_change_ends_an_idle_process_at_once_and_keeps_its_turbo() {
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let upstream = upstream(seen).await;
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake_agy(home.path());
    let work = workdir(home.path(), "work");
    let server = TestServer::start_at(home.path(), None).await;
    configure(&server, "agy", &program, "").await;
    let id = start(&server, "agy", &work, "hello").await;
    wait_for(&server, &id, "the turn", finished).await;
    let (status, body) = server.json("PUT", &format!("/api/composer-prefs/acp/{id}"), &json!({"permission": "turbo"})).await;
    assert_eq!(status, 200, "{body}");
    let turbo_lines = |detail: &Value| texts(detail).iter().filter(|(_, text)| text.starts_with("Turbo")).count();
    let before = turbo_lines(&wait_for(&server, &id, "Turbo", |detail| detail["summary"]["resident"]["turbo"]["on"] == true).await);
    assert_eq!(opened_with(&work).len(), 2);

    add_server(&server, "example-memory", upstream, "/mcp").await;
    let gone = tokio::time::timeout(
        Duration::from_secs(5),
        wait_for(&server, &id, "the process to end", |detail| detail["summary"]["resident"].is_null()),
    )
    .await
    .expect("ended at once, not when idle long enough");
    assert_eq!(gone["cliChoice"]["permission"], "turbo", "still Turbo while no process runs: {gone:#}");
    assert_eq!(opened_with(&work).len(), 2, "not started anew by itself");

    send(&server, &id, "hello again").await;
    let detail = wait_for(&server, &id, "the next turn", |detail| {
        finished(detail) && texts(detail).iter().filter(|(_, text)| text == "Hello from the agent").count() == 2
    })
    .await;
    assert_eq!(
        opened_with(&work).last().expect("reloaded"),
        &("session/load".to_string(), vec!["droppen-agents".to_string(), "example-memory".to_string()])
    );
    assert_eq!(detail["summary"]["resident"]["turbo"]["on"], true, "{detail:#}");
    assert_eq!(turbo_lines(&detail), before, "{:#?}", texts(&detail));
    server.stop().await;
}

/// Archiving a session ends its proxy tokens twice over: its process ends,
/// and with it the nonce its tokens carry (r1 M3); and the session is
/// revoked, which refuses even a token whose process is still held, here by
/// the test. Both ways to archive revoke: the HTTP route and the agents' MCP
/// (`archive_session`).
#[tokio::test]
async fn archiving_a_session_revokes_its_proxy_tokens() {
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let upstream = upstream(seen).await;
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake(home.path());
    let server = TestServer::start_at(home.path(), None).await;
    configure(&server, "fake", &program, "").await;
    add_server(&server, "example-memory", upstream, "/mcp").await;
    let secret = droppen_notify::notify::store::secret(&server.paths).await.expect("secret");
    let generation = droppen_drive::mcp::McpServerStore::of(&server.paths).get("example-memory").expect("server").generation;
    let url = format!("http://127.0.0.1:{}/api/mcp-proxy/example-memory", server.addr.port());
    let call = |token: String| {
        let url = url.clone();
        async move {
            let answer = reqwest::Client::builder().no_proxy().build().expect("client")
                .post(&url)
                .bearer_auth(&token)
                .header("accept", "application/json, text/event-stream")
                .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26"}}))
                .send()
                .await
                .expect("proxy");
            let status = answer.status().as_u16();
            (status, answer.text().await.unwrap_or_default())
        }
    };

    // The agents' MCP is used by another session of this server.
    let leader = start(&server, "fake", &workdir(home.path(), "work-leader"), "hello").await;
    wait_for(&server, &leader, "the leader's turn", finished).await;
    for (name, by_agents) in [("work-http", false), ("work-agents", true)] {
        let work = workdir(home.path(), name);
        let id = start(&server, "fake", &work, "hello").await;
        wait_for(&server, &id, "the turn", finished).await;
        let own = bridge_env(&work, "example-memory")[1].1.clone();
        assert_eq!(call(own.clone()).await.0, 200, "the session's own token works while it runs");
        // A token of a process the test holds: only the revocation ends it.
        let held = droppen_drive::mcp::lease::Lease::new(&server.paths, droppen_sessions::Source::Acp, &id);
        let scope = droppen_drive::mcp::TokenScope {
            source: droppen_sessions::Source::Acp,
            session_id: &id,
            agent_id: "fake",
            server_id: "example-memory",
            generation: &generation,
            nonce: held.nonce(),
        };
        let token = droppen_drive::mcp::mint_proxy_token_with_secret(&secret, droppen_instance::instance::DEFAULT_INSTANCE, scope).expect("mint");
        assert_eq!(call(token.clone()).await.0, 200);

        let (status, body) = if by_agents {
            let caller = droppen_drive::agents::token::mint_token_with_secret(&secret, droppen_instance::instance::DEFAULT_INSTANCE, droppen_sessions::Source::Acp, &leader);
            server
                .request(
                    "POST",
                    "/api/agents/sessions/archive",
                    &[("Content-Type", "application/json"), ("Authorization", &format!("Bearer {caller}"))],
                    json!({"target": format!("acp/{id}"), "reason": "done"}).to_string().as_bytes(),
                )
                .await
        } else {
            server.json("POST", &format!("/api/sessions/acp/{id}/archive"), &json!({})).await
        };
        assert_eq!(status, 200, "{name}: {body}");
        for (which, token) in [("the session's own", own), ("the held process's", token)] {
            let (status, body) = call(token).await;
            assert_eq!(status, 401, "{name}: {which} token: {body}");
            assert_eq!(serde_json::from_str::<Value>(&body).expect("json")["error"], "mcp_proxy_token_revoked", "{name}: {which}");
        }
        drop(held);
    }
    server.stop().await;
}

/// An agent that will not open a session with one of its extra MCP servers is
/// asked again without it: the session opens, with the others, and says which
/// one it runs without. An agent that does not say which loses them all, and
/// the session still opens.
#[tokio::test]
async fn a_server_the_agent_will_not_start_with_is_left_out_with_a_notice() {
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let upstream = upstream(seen).await;
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake(home.path());
    let server = TestServer::start_at(home.path(), None).await;
    configure(&server, "strict", &program, "FAKE_AGENT_MCP_STRICT=1").await;
    configure(&server, "quiet", &program, "FAKE_AGENT_MCP_STRICT=quiet").await;
    add_server(&server, "example-broken", upstream, "/broken").await;
    add_server(&server, "example-memory", upstream, "/mcp").await;
    let all = || vec!["droppen-agents".to_string(), "example-broken".to_string(), "example-memory".to_string()];

    let work = workdir(home.path(), "strict");
    let id = start(&server, "strict", &work, "call mcp example-memory recall").await;
    let detail = wait_for(&server, &id, "the turn", finished).await;
    assert_eq!(
        opened_with(&work),
        [
            ("session/new".to_string(), all()),
            ("session/new".to_string(), vec!["droppen-agents".to_string(), "example-memory".to_string()]),
        ],
        "asked again without the one it named"
    );
    let said = texts(&detail);
    let notice = mcp_notice(&detail);
    assert!(notice.contains("example-broken") && !notice.contains("example-memory"), "{notice}");
    assert!(said.iter().any(|(_, text)| text == "mcp said: recalled with [redacted]"), "the others still work: {said:#?}");

    let work = workdir(home.path(), "quiet");
    let id = start(&server, "quiet", &work, "hello").await;
    let detail = wait_for(&server, &id, "the turn", finished).await;
    assert_eq!(
        opened_with(&work),
        [
            ("session/new".to_string(), all()),
            ("session/new".to_string(), all()),
            ("session/new".to_string(), vec!["droppen-agents".to_string()])
        ],
        "naming none of them: asked again as it was, then without any"
    );
    let notice = mcp_notice(&detail);
    assert!(notice.contains("example-broken") && notice.contains("example-memory"), "{notice}");
    assert!(texts(&detail).iter().any(|(_, text)| text == "Hello from the agent"));
    server.stop().await;
}

/// A stdio MCP server, in Python: it says hello and echoes the
/// `EXAMPLE_TOKEN` it was started with when its tool is called, and writes its
/// own pid down beside itself so a test can see it go.
const STDIO_SERVER: &str = r#"#!/usr/bin/env python3
import json, os, sys
with open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "stdio-server.pid"), "a") as out:
    out.write(str(os.getpid()) + "\n")
for raw in sys.stdin:
    message = json.loads(raw)
    method, rid = message.get("method"), message.get("id")
    if method == "initialize":
        result = {"protocolVersion": "2025-03-26", "capabilities": {"tools": {}}, "serverInfo": {"name": "example-local"}}
    elif method == "tools/list":
        result = {"tools": [{"name": "recall", "inputSchema": {"type": "object"}}]}
    elif method == "tools/call":
        result = {"content": [{"type": "text", "text": "recalled with " + os.environ.get("EXAMPLE_TOKEN", "")}]}
    else:
        continue
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": rid, "result": result}) + "\n")
    sys.stdout.flush()
"#;

/// A server that runs a local command is hosted by this server: the agent
/// gets the same bridge as for any other, the command runs here with its
/// stored variable, and the variable never reaches the agent. Archiving the
/// session ends the process.
/// [`STDIO_SERVER`], installed in `scripts` and configured as
/// `example-local` with the credential.
async fn add_stdio_server(server: &TestServer, scripts: &Path) {
    let script = scripts.join("example-stdio.py");
    std::fs::write(&script, STDIO_SERVER).expect("script");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let (status, body) = server
        .json(
            "PUT",
            "/api/mcp-servers/example-local",
            &json!({"transport": "stdio", "command": script.to_string_lossy(), "env": format!("EXAMPLE_TOKEN={SECRET}")}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
}

/// The pids [`STDIO_SERVER`]s in `scripts` wrote down.
fn stdio_pids(scripts: &Path) -> Vec<i32> {
    std::fs::read_to_string(scripts.join("stdio-server.pid"))
        .expect("it ran")
        .lines()
        .map(|pid| pid.parse().expect("pid"))
        .collect()
}

fn pid_alive(pid: i32) -> bool {
    // SAFETY: signal 0 only asks whether a pid this test's server wrote down exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

#[tokio::test]
async fn a_stdio_server_runs_here_and_its_credential_never_reaches_the_agent() {
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake(home.path());
    let work = workdir(home.path(), "work");
    let scripts = workdir(home.path(), "scripts");
    let server = TestServer::start_at(home.path(), None).await;
    configure(&server, "fake", &program, "").await;
    add_stdio_server(&server, &scripts).await;

    let id = start(&server, "fake", &work, "call mcp example-local recall").await;
    let detail = wait_for(&server, &id, "the turn", finished).await;
    assert_eq!(opened_with(&work), [("session/new".to_string(), vec!["droppen-agents".to_string(), "example-local".to_string()])]);
    let env = bridge_env(&work, "example-local");
    let names: Vec<&str> = env.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["DROPPEN_MCP_URL", "DROPPEN_MCP_TOKEN"], "the server's command and variables stay here");
    let started = lines(&work.join("agent-mcp.jsonl"));
    assert_eq!(started[0]["tools"], json!(["recall"]), "{started:#?}");
    let said = texts(&detail);
    assert!(said.iter().any(|(_, text)| text == "mcp said: recalled with [redacted]"), "{said:#?}");
    assert!(detail["items"].as_array().expect("items").iter().all(|item| item["mcpNotice"].is_null()), "nothing left out");

    let (_, api) = server.get(&format!("/api/sessions/acp/{id}")).await;
    assert!(!api.contains(SECRET));
    assert!(!std::fs::read_to_string(transcript(&server, "fake", &id)).expect("transcript").contains(SECRET));
    assert_eq!(files_containing(&work, SECRET), Vec::<PathBuf>::new(), "nothing the agent sees holds it");

    // It ran as a process of this server's, and archiving the session ends it.
    let pids = stdio_pids(&scripts);
    let (status, body) = server.json("POST", &format!("/api/sessions/acp/{id}/archive"), &json!({})).await;
    assert_eq!(status, 200, "{body}");
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while pids.iter().any(|&pid| pid_alive(pid)) && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(pids.iter().all(|&pid| !pid_alive(pid)), "its processes end with the session");
    server.stop().await;
}

/// r1 M3: Droppen stopping, as on `SIGTERM`, stops the processes it runs
/// for its stdio servers. Unlike a terminal's shim or an app, which the next
/// start adopts, nothing would: their clients were this server's.
#[tokio::test]
async fn droppen_stopping_stops_the_processes_of_its_stdio_servers() {
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake(home.path());
    let work = workdir(home.path(), "work");
    let scripts = workdir(home.path(), "scripts");
    let mut server = TestServer::start_at(home.path(), None).await;
    configure(&server, "fake", &program, "").await;
    add_stdio_server(&server, &scripts).await;
    let id = start(&server, "fake", &work, "call mcp example-local recall").await;
    wait_for(&server, &id, "the turn", finished).await;
    let pids = stdio_pids(&scripts);
    assert!(pids.iter().all(|&pid| pid_alive(pid)), "running while its session is");

    let task = server.shutdown_like_sigterm().expect("the server task");
    assert!(pids.iter().all(|&pid| !pid_alive(pid)), "stopped with Droppen");
    let _ = tokio::time::timeout(Duration::from_secs(5), task).await;
}

/// Everything Droppen logs, at every level, as `target: field=value …` lines.
#[derive(Clone, Default)]
struct Logs(Arc<Mutex<String>>);

impl Logs {
    fn text(&self) -> String {
        self.0.lock().unwrap().clone()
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

/// A subscriber that keeps every span's and event's fields in its [`Logs`].
struct Capture {
    logs: Logs,
    next_span: std::sync::atomic::AtomicU64,
}

impl Capture {
    fn keep(&self, target: &str, fields: impl FnOnce(&mut Fields<'_>)) {
        let mut line = target.to_string();
        fields(&mut Fields(&mut line));
        let mut logs = self.logs.0.lock().unwrap();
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

/// Droppen's own tracing output, at every level, holds no credential of an
/// extra MCP server (a header value, a URL query value) and no proxy token,
/// through a whole session: its bridge reaching the server through the proxy,
/// a server whose upstream refuses, a token renewal, a check, and the archive.
/// The bridge's stderr holds no token either.
#[tokio::test]
async fn droppen_logs_no_credential_and_no_proxy_token_at_any_level() {
    const QUERY_SECRET: &str = "example-query-bbbbbbbb";
    let logs = Logs::default();
    let capture = Capture {
        logs: logs.clone(),
        next_span: std::sync::atomic::AtomicU64::new(1),
    };
    // Process-wide where it can be (each test is its own process under
    // nextest), so a thread outside the runtime is heard too.
    let _thread_only = tracing::subscriber::set_global_default(capture).err().map(|_| {
        tracing::subscriber::set_default(Capture {
            logs: logs.clone(),
            next_span: std::sync::atomic::AtomicU64::new(1),
        })
    });

    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let upstream = upstream(Arc::clone(&seen)).await;
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake(home.path());
    let work = workdir(home.path(), "work");
    let server = TestServer::start_at(home.path(), None).await;
    configure(&server, "fake", &program, "").await;
    add_server(&server, "example-memory", upstream, &format!("/mcp?key={QUERY_SECRET}")).await;
    add_server(&server, "example-broken", upstream, "/broken").await;

    let id = start(&server, "fake", &work, "call mcp example-memory recall").await;
    let detail = wait_for(&server, &id, "the turn", finished).await;
    assert!(
        texts(&detail).iter().any(|(_, text)| text == "mcp said: recalled with [redacted]"),
        "the session reached the server: {detail:#}"
    );
    let token = bridge_env(&work, "example-memory")[1].1.clone();

    // A renewal, as the bridge would make it.
    let (status, body) = server
        .request(
            "POST",
            "/api/mcp-proxy/example-memory/token",
            &[("Authorization", &format!("Bearer {token}"))],
            &[],
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let renewed = serde_json::from_str::<Value>(&body).expect("json")["token"].as_str().expect("token").to_string();
    let (status, body) = server.request("POST", "/api/mcp-servers/example-broken/check", &[], &[]).await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = server.json("POST", &format!("/api/sessions/acp/{id}/archive"), &json!({})).await;
    assert_eq!(status, 200, "{body}");
    server.stop().await;

    let logged = logs.text();
    assert!(logged.contains("mcp proxy: renewed a session's token"), "the capture hears Droppen: {logged}");
    assert!(logged.contains("example-memory"), "{logged}");
    for needle in [SECRET, QUERY_SECRET, token.as_str(), renewed.as_str(), "rhm1."] {
        let at = logged.find(needle);
        let around = at.and_then(|at| logged.get(at.saturating_sub(200)..(at + 200).min(logged.len()))).unwrap_or_default();
        assert!(at.is_none(), "a {} byte needle is in Droppen's logs: {around}", needle.len());
    }
    let stderr = std::fs::read_to_string(work.join("mcp-example-memory.stderr")).unwrap_or_default();
    assert!(!stderr.contains("rhm1.") && !stderr.contains(SECRET), "the bridge's stderr: {stderr}");
}

/// A call of the proxy for `example-memory` with `token`: its status.
async fn proxy_status(server: &TestServer, token: &str) -> u16 {
    reqwest::Client::builder().no_proxy().build().expect("client")
        .post(format!("http://127.0.0.1:{}/api/mcp-proxy/example-memory", server.addr.port()))
        .bearer_auth(token)
        .header("accept", "application/json, text/event-stream")
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26"}}))
        .send()
        .await
        .expect("proxy")
        .status()
        .as_u16()
}

/// The stand-in installed as a program called `agy`, whose Turbo flag is
/// known for the agent `agy`.
fn install_fake_agy(home: &Path) -> PathBuf {
    let bin = home.join("agy-bin");
    std::fs::create_dir_all(&bin).expect("bin dir");
    let path = bin.join("agy");
    std::fs::write(&path, FAKE_AGENT).expect("fake agent");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    path
}

/// r1 L8: a session switched into Turbo is started anew with its extra MCP
/// servers given again: the reload carries the bridge, with a token of the
/// new process; the old process's token ended with it.
#[tokio::test]
async fn a_turbo_switch_gives_the_new_process_its_extra_mcp_servers() {
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let upstream = upstream(seen).await;
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake_agy(home.path());
    let work = workdir(home.path(), "work");
    let server = TestServer::start_at(home.path(), None).await;
    configure(&server, "agy", &program, "").await;
    add_server(&server, "example-memory", upstream, "/mcp").await;
    let id = start(&server, "agy", &work, "hello").await;
    wait_for(&server, &id, "the turn", finished).await;
    let first = bridge_env(&work, "example-memory")[1].1.clone();

    let (status, body) = server.json("PUT", &format!("/api/composer-prefs/acp/{id}"), &json!({"permission": "turbo"})).await;
    assert_eq!(status, 200, "{body}");
    wait_for(&server, &id, "the reload in Turbo", |_| opened_with(&work).len() == 2).await;
    assert_eq!(opened_with(&work)[1], ("session/load".to_string(), vec!["droppen-agents".to_string(), "example-memory".to_string()]));
    let second = bridge_env(&work, "example-memory")[1].1.clone();
    assert_ne!(first, second, "a token of the new process");
    assert_eq!(proxy_status(&server, &second).await, 200);
    assert_eq!(proxy_status(&server, &first).await, 401, "the old process's token ended with it");
    server.stop().await;
}

/// r1 M2, DD-751 grace: tokens past their expiry, but within the grace a
/// bridge renews them in, start nothing anew; past the grace too (the machine
/// slept that long), they are replaced before the session's next turn: its
/// process is started anew, the session reloaded, and the turn reaches the
/// server with a new token. How long that restart takes is printed.
#[tokio::test]
async fn expired_tokens_are_replaced_by_a_new_process_before_the_next_turn() {
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let upstream = upstream(seen).await;
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake(home.path());
    let work = workdir(home.path(), "work");
    let server = TestServer::start_at(home.path(), None).await;
    configure(&server, "fake", &program, "").await;
    add_server(&server, "example-memory", upstream, "/mcp").await;
    let id = start(&server, "fake", &work, "hello").await;
    wait_for(&server, &id, "the turn", finished).await;
    let first = bridge_env(&work, "example-memory")[1].1.clone();
    let said = |detail: &Value| texts(detail).iter().filter(|(_, text)| text == "mcp said: recalled with [redacted]").count();

    // The wall clock jumps past the tokens' expiry, within the grace.
    droppen_drive::mcp::lease::age(&server.paths, Duration::from_secs(25 * 60 * 60));
    send(&server, &id, "call mcp example-memory recall").await;
    wait_for(&server, &id, "the call within the grace", |detail| finished(detail) && said(detail) == 1).await;
    assert_eq!(opened_with(&work).len(), 1, "no restart within the grace");

    // And past the grace.
    droppen_drive::mcp::lease::age(&server.paths, droppen_drive::mcp::lease::RENEWAL_GRACE);
    let started = std::time::Instant::now();
    send(&server, &id, "call mcp example-memory recall").await;
    wait_for(&server, &id, "the call after the restart", |detail| finished(detail) && said(detail) == 2).await;
    let with_restart = started.elapsed();
    assert_eq!(opened_with(&work).len(), 2, "started anew before the turn");
    assert_eq!(opened_with(&work)[1], ("session/load".to_string(), vec!["droppen-agents".to_string(), "example-memory".to_string()]));
    let second = bridge_env(&work, "example-memory")[1].1.clone();
    assert_ne!(first, second);
    assert_eq!(proxy_status(&server, &second).await, 200);
    assert_eq!(proxy_status(&server, &first).await, 401);

    let started = std::time::Instant::now();
    send(&server, &id, "call mcp example-memory recall").await;
    wait_for(&server, &id, "the call without one", |detail| finished(detail) && said(detail) == 3).await;
    let without = started.elapsed();
    assert_eq!(opened_with(&work).len(), 2, "no restart while the tokens are good");
    eprintln!(
        "respawn + session/load between turns: about {:?} (turn with it {with_restart:?}, without {without:?})",
        with_restart.saturating_sub(without)
    );
    server.stop().await;
}

/// r1 L8: the file guard is on the path a real session starts by: an agent
/// asking for the instance's database is refused, and nothing of it reaches
/// the transcript.
#[tokio::test]
async fn a_real_session_cannot_read_droppens_database_through_the_file_tools() {
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake(home.path());
    let work = workdir(home.path(), "work");
    let server = TestServer::start_at(home.path(), None).await;
    configure(&server, "fake", &program, "").await;
    let db = server.paths.instance_db();
    assert!(db.exists(), "{}", db.display());
    let id = start(&server, "fake", &work, &format!("read file {}", db.display())).await;
    let detail = wait_for(&server, &id, "the read", finished).await;
    let said = texts(&detail);
    assert!(said.iter().any(|(_, text)| text == "refused -32602"), "{said:#?}");
    assert!(!said.iter().any(|(_, text)| text.starts_with("read:")), "{said:#?}");
    std::fs::write(work.join("notes.txt"), "mine").expect("notes");
    send(&server, &id, &format!("read file {}", work.join("notes.txt").display())).await;
    let detail = wait_for(&server, &id, "the own read", |detail| finished(detail) && texts(detail).iter().any(|(_, text)| text == "read: mine")).await;
    assert!(texts(&detail).iter().any(|(_, text)| text == "read: mine"));
    server.stop().await;
}

/// r1 L3: a refusal that is not about the MCP servers, though it names them
/// in passing, costs the session none of them: it is tried again as it was.
#[tokio::test]
async fn a_refusal_not_about_the_servers_is_tried_again_with_them() {
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let upstream = upstream(seen).await;
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake(home.path());
    let work = workdir(home.path(), "work");
    let server = TestServer::start_at(home.path(), None).await;
    configure(&server, "fake", &program, "FAKE_AGENT_MCP_STRICT=flaky").await;
    add_server(&server, "example-memory", upstream, "/mcp").await;
    let id = start(&server, "fake", &work, "call mcp example-memory recall").await;
    let detail = wait_for(&server, &id, "the call", finished).await;
    let all = vec!["droppen-agents".to_string(), "example-memory".to_string()];
    assert_eq!(opened_with(&work), [("session/new".to_string(), all.clone()), ("session/new".to_string(), all)]);
    let said = texts(&detail);
    assert!(said.iter().any(|(_, text)| text == "mcp said: recalled with [redacted]"), "{said:#?}");
    assert!(!said.iter().any(|(role, text)| role == "system" && text.contains("extra MCP")), "no notice: {said:#?}");
    server.stop().await;
}
