//! ACP sessions end to end, against a stand-in ACP agent.
//!
//! The stand-in (`support/fake_acp_agent.py`) speaks the ACP the driver uses and
//! writes down everything it is sent, in the session's working directory. It
//! is configured the way a user configures a real agent: through
//! `PUT /api/acp/agents/{id}`, with an absolute executable, its arguments and a
//! variable of its own — so these tests never touch `PATH`. It gives every
//! session it creates the same id, which is what two different agents may do.

use crate::common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use common::TestServer;
use serde_json::{json, Value};

const FAKE_AGENT: &str = include_str!("../support/fake_acp_agent.py");
/// The id the stand-in gives every session it creates.
const SESSION: &str = "f00dfeed0123456789abcdef01234567";

/// The stand-in, written into `home` and made executable.
fn install_fake(home: &Path) -> PathBuf {
    let bin = home.join("bin");
    std::fs::create_dir_all(&bin).expect("bin dir");
    let path = bin.join("fake-agent");
    std::fs::write(&path, FAKE_AGENT).expect("fake agent");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    path
}

/// Configure the stand-in as the agent `id`, with one variable of the user's
/// own: `FAKE_AGENT_MARK=<mark>`.
async fn configure_as(server: &TestServer, id: &str, program: &Path, mark: &str) {
    let (status, body) = server
        .json(
            "PUT",
            &format!("/api/acp/agents/{id}"),
            &json!({
                "name": format!("Fake {id}"),
                "command": program.to_string_lossy(),
                "args": ["--acp", "--stdio"],
                "env": format!("FAKE_AGENT_MARK={mark}"),
            }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let settings: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(settings["id"], id);
    assert_eq!(settings["envNames"], json!(["FAKE_AGENT_MARK"]));
    assert_eq!(settings["name"], format!("Fake {id}"));
    assert!(!body.contains(mark), "a value is never sent back: {body}");
}

/// The stand-in as the agent `fake`.
async fn configure(server: &TestServer, program: &Path) {
    configure_as(server, "fake", program, "from-settings").await;
}

/// The stand-in as the agent `id`, with the variables `env`.
async fn configure_env(server: &TestServer, id: &str, program: &Path, env: &str) {
    let (status, body) = server
        .json(
            "PUT",
            &format!("/api/acp/agents/{id}"),
            &json!({"command": program.to_string_lossy(), "args": ["--acp", "--stdio"], "env": env}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
}

/// Whether the stand-in in `workdir` was sent `method`.
fn was_sent(workdir: &Path, method: &str) -> bool {
    calls(workdir).iter().any(|call| call["method"] == method)
}

/// Start a session on the agent `agent`; this server's id for it.
async fn start(server: &TestServer, agent: &str, workdir: &Path, text: &str) -> String {
    let (status, body) = server
        .json(
            "POST",
            "/api/sessions/new",
            &json!({"source": "acp", "acpAgent": agent, "cwd": workdir, "text": text}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    serde_json::from_str::<Value>(&body).expect("json")["id"]
        .as_str()
        .expect("id")
        .to_string()
}

/// The `session` record a transcript opens with.
fn header(server: &TestServer, agent: &str, id: &str) -> Value {
    let file = droppen_provider_acp::sessions::AcpTranscripts::of(&server.paths).dir().join(agent).join(format!("{id}.jsonl"));
    let text = std::fs::read_to_string(&file).unwrap_or_else(|error| panic!("{}: {error}", file.display()));
    serde_json::from_str(text.lines().next().expect("a first line")).expect("json")
}

/// What the stand-in was sent, in order.
fn calls(workdir: &Path) -> Vec<Value> {
    std::fs::read_to_string(workdir.join("agent-calls.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).expect("call"))
        .collect()
}

/// Every line the stand-in in `workdir` read, as it came: the requests this
/// client sent and its answers to the stand-in's own.
fn stdin_lines(workdir: &Path) -> Vec<String> {
    std::fs::read_to_string(workdir.join("agent-stdin.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// `line` with `value` written as JSON (a path, escaped as the wire has it).
fn with_json(line: &str, placeholder: &str, value: impl serde::Serialize) -> String {
    line.replace(placeholder, &serde_json::to_string(&value).expect("json"))
}

/// Poll the session's detail until `done` says so.
async fn wait_for(server: &TestServer, id: &str, what: &str, done: impl Fn(&Value) -> bool) -> Value {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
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

fn texts(detail: &Value) -> Vec<(String, String, String)> {
    detail["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| {
            (
                item["role"].as_str().unwrap_or_default().to_string(),
                item["kind"].as_str().unwrap_or_default().to_string(),
                item["text"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

fn finished(detail: &Value) -> bool {
    detail["injection"]["state"] != "running" && !detail["injection"].is_null()
}

fn item(role: &str, kind: &str, text: &str) -> (String, String, String) {
    (role.into(), kind.into(), text.into())
}

#[tokio::test]
async fn an_acp_session_is_created_streamed_interrupted_reopened_and_archived() {
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake(home.path());
    let workdir = home.path().join("work");
    std::fs::create_dir_all(&workdir).expect("workdir");

    let server = TestServer::start_at(home.path(), None).await;
    configure(&server, &program).await;

    // A new session: this server names it, the agent's own id is kept beside
    // it, and the first turn is on screen.
    let id = start(&server, "fake", &workdir, "hi there").await;
    assert_ne!(id, SESSION, "the id is this server's, not the agent's");
    let recorded = header(&server, "fake", &id);
    assert_eq!(
        (&recorded["id"], &recorded["agent"], &recorded["agentSessionId"]),
        (&json!(id), &json!("fake"), &json!(SESSION))
    );
    let detail = wait_for(&server, &id, "the first turn", finished).await;
    assert_eq!(detail["injection"]["state"], "ok", "{detail:#}");
    assert_eq!(
        texts(&detail),
        vec![
            item("user", "text", "hi there"),
            item("assistant", "thinking", "Thinking about hi there"),
            item("assistant", "tool_use", "echo hi"),
            item("user", "tool_result", "hi"),
            item("assistant", "text", "Hello from the agent"),
        ]
    );
    assert_eq!(detail["summary"]["scope"], "owned");
    assert_eq!(detail["summary"]["acpAgent"], "fake");
    assert_eq!(detail["summary"]["title"], "hi there");
    assert_eq!(detail["canSend"], true);
    assert_eq!(
        (detail["contextTokens"].as_u64(), detail["contextWindow"].as_u64()),
        (Some(4020), Some(128000)),
        "the agent's own usage reading"
    );

    let sent = calls(&workdir);
    let methods: Vec<&str> = sent.iter().map(|call| call["method"].as_str().unwrap_or_default()).collect();
    assert_eq!(methods, vec!["initialize", "session/new", "session/prompt"]);
    assert_eq!(
        sent[1]["params"]["cwd"],
        json!(workdir.canonicalize().unwrap()),
        "the agent runs where it was asked to"
    );
    assert!(
        sent.iter().all(|call| call["mark"] == "from-settings"),
        "the configured environment reaches the agent"
    );

    // It lists with the other sessions, and says which agent it runs on.
    let list = server.get_json("/api/sessions?source=acp").await;
    assert_eq!(list["sessions"][0]["id"], json!(id), "{list:#}");
    assert_eq!(list["sessions"][0]["acpAgent"], "fake", "{list:#}");

    // A second message goes to the same process.
    let (status, body) = server
        .json("POST", &format!("/api/sessions/acp/{id}/message"), &json!({"text": "again"}))
        .await;
    assert_eq!(status, 200, "{body}");
    let detail = wait_for(&server, &id, "the second turn", |detail| texts(detail).len() == 10 && finished(detail)).await;
    assert_eq!(texts(&detail)[5], item("user", "text", "again"));
    assert_eq!(
        calls(&workdir).iter().filter(|call| call["method"] == "initialize").count(),
        1,
        "one process"
    );

    // A turn that does not end on its own is stopped from here.
    server
        .json("POST", &format!("/api/sessions/acp/{id}/message"), &json!({"text": "wait for me"}))
        .await;
    wait_for(&server, &id, "the long turn to start", |detail| detail["injection"]["state"] == "running").await;
    wait_for(&server, &id, "the long turn to stream", |detail| {
        texts(detail).last().is_some_and(|last| last.2 == "Working on it")
    })
    .await;
    let (status, body) = server.json("POST", &format!("/api/sessions/acp/{id}/interrupt"), &json!({})).await;
    assert_eq!(status, 200, "{body}");
    let detail = wait_for(&server, &id, "the interruption", finished).await;
    assert_eq!(detail["injection"]["interrupted"], true, "{detail:#}");
    assert_eq!(texts(&detail).last(), Some(&item("system", "text", "Interrupted")));
    let cancel = calls(&workdir).into_iter().find(|call| call["method"] == "session/cancel").expect("cancelled");
    assert_eq!(cancel["params"]["sessionId"], json!(SESSION), "the agent is spoken to by its own id");

    // A restart loses the process, not the session: the next message reopens
    // it, and the agent's replay is not written over the transcript that has it.
    server.stop().await;
    let server = TestServer::start_at(home.path(), None).await;
    let before = texts(&server.get_json(&format!("/api/sessions/acp/{id}")).await).len();
    let (status, body) = server
        .json("POST", &format!("/api/sessions/acp/{id}/message"), &json!({"text": "still there?"}))
        .await;
    assert_eq!(status, 200, "{body}");
    let detail = wait_for(&server, &id, "the reopened turn", |detail| {
        texts(detail).len() == before + 5 && finished(detail)
    })
    .await;
    assert!(
        !texts(&detail).iter().any(|item| item.2 == "an old answer"),
        "the replay is not duplicated"
    );
    let load = calls(&workdir)
        .into_iter()
        .find(|call| call["method"] == "session/load")
        .expect("reopened with session/load");
    assert_eq!(load["params"]["sessionId"], json!(SESSION));

    // Every line it was sent, as the agent reads it: the requests' ids count up
    // per process, and the version and the working directory are this run's.
    // Both `session/new` and `session/load` carry the `droppen-agents` stdio
    // MCP server with a loopback URL for the running server and a stateless
    // `rha1` capability token for this session (identical across restart).
    let raw_lines = stdin_lines(&workdir);
    let extract_mcp = |line: &str| -> (String, String) {
        let v: Value = serde_json::from_str(line).expect("json");
        let servers = v["params"]["mcpServers"].as_array().expect("mcpServers array");
        assert_eq!(servers.len(), 1, "expected droppen-agents MCP server: {v:#}");
        assert_eq!(servers[0]["name"], "droppen-agents");
        assert_eq!(servers[0]["args"], json!(["mcp-agents"]));
        let env = servers[0]["env"].as_array().expect("env array");
        let get_env = |name: &str| {
            env.iter()
                .find(|e| e["name"] == name)
                .and_then(|e| e["value"].as_str())
                .unwrap_or_else(|| panic!("missing env {name} in {servers:#?}"))
                .to_string()
        };
        (get_env("DROPPEN_AGENTS_URL"), get_env("DROPPEN_AGENTS_TOKEN"))
    };
    let (new_url, new_token) = extract_mcp(&raw_lines[1]);
    let (load_url, load_token) = extract_mcp(&raw_lines[7]);
    assert!(new_url.starts_with("http://127.0.0.1:"), "{new_url}");
    assert_eq!(load_url, format!("http://127.0.0.1:{}", server.addr.port()));
    assert!(new_token.starts_with("rha1."), "{new_token}");
    assert_eq!(new_token, load_token, "stateless rha1 token survives restart");

    let strip_mcp = |line: &str| -> String {
        let mut v: Value = serde_json::from_str(line).expect("json");
        if v.get("params").and_then(|p| p.get("mcpServers")).is_some() {
            v["params"]["mcpServers"] = json!([]);
            serde_json::to_string(&v).expect("json")
        } else {
            line.to_string()
        }
    };
    let normalized_lines: Vec<String> = raw_lines.iter().map(|l| strip_mcp(l)).collect();
    let cwd = workdir.canonicalize().unwrap();
    let wire = |line: &str| with_json(&with_json(line, "VERSION", env!("CARGO_PKG_VERSION")), "CWD", &cwd);
    let initialize = wire(r#"{"jsonrpc":"2.0","id":"droppen-1","method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{"fs":{"readTextFile":true,"writeTextFile":true},"terminal":true,"auth":{"terminal":false}},"clientInfo":{"name":"droppen","title":"Droppen","version":VERSION}}}"#);
    assert_eq!(
        normalized_lines,
        vec![
            initialize.clone(),
            wire(r#"{"jsonrpc":"2.0","id":"droppen-2","method":"session/new","params":{"cwd":CWD,"mcpServers":[]}}"#),
            wire(r#"{"jsonrpc":"2.0","id":"droppen-3","method":"session/prompt","params":{"sessionId":"f00dfeed0123456789abcdef01234567","prompt":[{"type":"text","text":"hi there"}]}}"#),
            wire(r#"{"jsonrpc":"2.0","id":"droppen-4","method":"session/prompt","params":{"sessionId":"f00dfeed0123456789abcdef01234567","prompt":[{"type":"text","text":"again"}]}}"#),
            wire(r#"{"jsonrpc":"2.0","id":"droppen-5","method":"session/prompt","params":{"sessionId":"f00dfeed0123456789abcdef01234567","prompt":[{"type":"text","text":"wait for me"}]}}"#),
            wire(r#"{"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"f00dfeed0123456789abcdef01234567"}}"#),
            initialize,
            wire(r#"{"jsonrpc":"2.0","id":"droppen-2","method":"session/load","params":{"mcpServers":[],"cwd":CWD,"sessionId":"f00dfeed0123456789abcdef01234567"}}"#),
            wire(r#"{"jsonrpc":"2.0","id":"droppen-3","method":"session/prompt","params":{"sessionId":"f00dfeed0123456789abcdef01234567","prompt":[{"type":"text","text":"still there?"}]}}"#),
        ]
    );

    // Archived, it leaves the list.
    let (status, body) = server.json("POST", &format!("/api/sessions/acp/{id}/archive"), &json!({})).await;
    assert_eq!(status, 200, "{body}");
    let list = server.get_json("/api/sessions?source=acp").await;
    assert_eq!(list["sessions"], json!([]), "{list:#}");
    server.stop().await;
}

#[tokio::test]
async fn a_calls_later_title_and_input_reach_the_line_already_drawn() {
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake(home.path());
    let workdir = home.path().join("work");
    std::fs::create_dir_all(&workdir).expect("workdir");

    let server = TestServer::start_at(home.path(), None).await;
    configure(&server, &program).await;

    let id = start(&server, "fake", &workdir, "terse").await;
    // While the call runs, the update's title has taken the tool name's place
    // on the line, and the call still has only the one line.
    let detail = wait_for(&server, &id, "the refined call", |detail| {
        texts(detail).iter().any(|(_, _, text)| text == "List current directory")
    })
    .await;
    assert_eq!(tool_uses(&detail).len(), 1, "{detail:#}");

    let detail = wait_for(&server, &id, "the turn", finished).await;
    let calls = tool_uses(&detail);
    assert_eq!(calls.len(), 1, "{detail:#}");
    assert_eq!(calls[0]["text"], "List current directory");
    assert_eq!(calls[0]["detail"], json!("{\n  \"command\": \"ls -la\"\n}"));
    server.stop().await;
}

/// The `tool_use` items of a session detail.
fn tool_uses(detail: &Value) -> Vec<&Value> {
    detail["items"].as_array().expect("items").iter().filter(|item| item["kind"] == "tool_use").collect()
}

/// What this client answers an agent's own requests, line for line: a
/// permission is held open until approved over the API, files and terminals are
/// served, and a method nobody offers is an error. Each answer echoes a string,
/// number or null id as it came; a request under any other id is not run and is
/// refused under null.
#[tokio::test]
async fn the_agents_requests_are_answered_in_these_lines() {
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake(home.path());
    let workdir = home.path().join("work");
    std::fs::create_dir_all(&workdir).expect("workdir");
    std::fs::write(workdir.join("notes.txt"), "one\ntwo\nthree\n").expect("notes");
    let server = TestServer::start_at(home.path(), None).await;
    configure(&server, &program).await;

    let id = start(&server, "fake", &workdir, "ask the client").await;
    // Wait until the permission prompt arrives and approve it through the route.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let perm_id = loop {
        let perms = server.get_json(&format!("/api/sessions/acp/{id}/permissions")).await;
        if let Some(first) = perms["permissions"].as_array().and_then(|list| list.first()) {
            assert_eq!(first["title"], "rm -rf build");
            assert_eq!(first["toolName"], "shell");
            assert_eq!(first["state"], "pending");
            assert_eq!(first["options"][0]["id"], "once");
            break first["requestId"].as_str().expect("requestId").to_string();
        }
        assert!(std::time::Instant::now() < deadline, "timed out waiting for permission prompt: {perms:#}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    };
    let detail_while_waiting = server.get_json(&format!("/api/sessions/acp/{id}")).await;
    assert_eq!(detail_while_waiting["summary"]["asking"], true, "asking while waiting for permission");
    let (status, body) = server
        .json("POST", &format!("/api/sessions/acp/{id}/permissions/{perm_id}"), &json!({"optionId": "once"}))
        .await;
    assert_eq!(status, 200, "{body}");
    let settled: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(settled["permission"]["state"], "resolved");
    assert_eq!(settled["permission"]["selectedOptionId"], "once");
    // A second decision loses the race with 409 permission_settled.
    let (status, body) = server
        .json("POST", &format!("/api/sessions/acp/{id}/permissions/{perm_id}"), &json!({"optionId": "once"}))
        .await;
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("permission_settled"), "{body}");

    wait_for(&server, &id, "the turn", finished).await;
    let answers: Vec<String> = stdin_lines(&workdir).into_iter().filter(|line| !line.contains("\"method\"")).collect();
    assert_eq!(
        answers,
        [
            r#"{"jsonrpc":"2.0","id":1,"result":{"outcome":{"outcome":"selected","optionId":"once"}}}"#,
            r#"{"jsonrpc":"2.0","id":2,"result":{"content":"two\n"}}"#,
            r#"{"jsonrpc":"2.0","id":3,"result":{}}"#,
            r#"{"jsonrpc":"2.0","id":4,"result":{"terminalId":"term-1"}}"#,
            r#"{"jsonrpc":"2.0","id":5,"result":{"exitCode":3}}"#,
            r#"{"jsonrpc":"2.0","id":6,"result":{"output":"done","truncated":false,"exitStatus":{"exitCode":3}}}"#,
            r#"{"jsonrpc":"2.0","id":7,"result":{}}"#,
            r#"{"jsonrpc":"2.0","id":8,"error":{"code":-32601,"message":"nope/method is not supported by Droppen"}}"#,
            r#"{"jsonrpc":"2.0","id":"s-1","result":{}}"#,
            r#"{"jsonrpc":"2.0","id":9223372036854775808,"result":{}}"#,
            r#"{"jsonrpc":"2.0","id":1.5,"result":{}}"#,
            r#"{"jsonrpc":"2.0","id":null,"result":{}}"#,
            r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"Invalid request"}}"#,
            r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"Invalid request"}}"#,
            r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"Invalid request"}}"#,
        ]
    );
    assert_eq!(std::fs::read_to_string(workdir.join("out.txt")).expect("written"), "written");
    // Which of the requests under each id form were run.
    let ran: Vec<(&str, bool)> = ["string", "big", "fraction", "null", "boolean", "object", "array"]
        .into_iter()
        .map(|name| (name, std::fs::read_to_string(workdir.join(format!("id-{name}.txt"))).is_ok_and(|text| text == name)))
        .collect();
    assert_eq!(
        ran,
        [("string", true), ("big", true), ("fraction", true), ("null", true), ("boolean", false), ("object", false), ("array", false)]
    );
    server.stop().await;
}

#[tokio::test]
async fn an_interrupted_acp_turn_cancels_its_pending_permission() {
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake(home.path());
    let workdir = home.path().join("work");
    std::fs::create_dir_all(&workdir).expect("workdir");
    std::fs::write(workdir.join("notes.txt"), "one\ntwo\nthree\n").expect("notes");
    let server = TestServer::start_at(home.path(), None).await;
    configure(&server, &program).await;

    let id = start(&server, "fake", &workdir, "ask the client").await;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let perms = server.get_json(&format!("/api/sessions/acp/{id}/permissions")).await;
        if perms["permissions"].as_array().is_some_and(|list| !list.is_empty()) {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "timed out waiting for permission prompt: {perms:#}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let (status, body) = server.json("POST", &format!("/api/sessions/acp/{id}/interrupt"), &json!({})).await;
    assert_eq!(status, 200, "{body}");
    wait_for(&server, &id, "the turn", finished).await;
    let perms = server.get_json(&format!("/api/sessions/acp/{id}/permissions")).await;
    assert_eq!(perms["permissions"][0]["state"], "cancelled", "{perms:#}");
    let answers: Vec<String> = stdin_lines(&workdir).into_iter().filter(|line| !line.contains("\"method\"")).collect();
    assert_eq!(answers[0], r#"{"jsonrpc":"2.0","id":1,"result":{"outcome":{"outcome":"cancelled"}}}"#);
    server.stop().await;
}

#[tokio::test]
async fn a_session_this_server_lost_is_given_the_agents_own_history() {
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake(home.path());
    let workdir = home.path().join("work");
    std::fs::create_dir_all(&workdir).expect("workdir");
    let server = TestServer::start_at(home.path(), None).await;
    configure(&server, &program).await;

    // A transcript with nothing in it but which session it is and where it
    // ran: what is left when the conversation this server wrote down is gone.
    let id = "9b2f61c4-56f1-4c1e-9a4d-0d1f2e3c4b5a";
    let dir = droppen_provider_acp::sessions::AcpTranscripts::of(&server.paths).dir().join("fake");
    std::fs::create_dir_all(&dir).expect("dir");
    std::fs::write(
        dir.join(format!("{id}.jsonl")),
        format!(
            "{}\n",
            json!({"type": "session", "id": id, "agent": "fake", "agentSessionId": SESSION, "cwd": workdir, "timestamp": "2026-10-01T10:00:00.000Z"})
        ),
    )
    .expect("transcript");

    let (status, body) = server
        .json("POST", &format!("/api/sessions/acp/{id}/message"), &json!({"text": "remember?"}))
        .await;
    assert_eq!(status, 200, "{body}");
    let detail = wait_for(&server, id, "the turn", finished).await;
    let texts = texts(&detail);
    assert_eq!(texts[0], item("user", "text", "an old question"));
    assert_eq!(texts[1], item("assistant", "text", "an old answer"));
    assert_eq!(texts[2], item("user", "text", "remember?"));
    let load = calls(&workdir).into_iter().find(|call| call["method"] == "session/load").expect("reopened");
    assert_eq!(load["params"]["sessionId"], json!(SESSION), "reopened by the agent's id");
    server.stop().await;
}

#[tokio::test]
async fn what_the_agent_cannot_do_is_refused_before_it_starts() {
    let home = tempfile::tempdir().expect("tempdir");
    let workdir = home.path().join("work");
    std::fs::create_dir_all(&workdir).expect("workdir");
    let server = TestServer::start_at(home.path(), None).await;

    // A start that names no agent, or one that is not configured, is refused
    // before anything runs, and says why.
    let (status, body) = server
        .json("POST", "/api/sessions/new", &json!({"source": "acp", "cwd": workdir, "text": "hi"}))
        .await;
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("acpAgent"), "{body}");
    let (status, body) = server
        .json(
            "POST",
            "/api/sessions/new",
            &json!({"source": "acp", "acpAgent": "fake", "cwd": workdir, "text": "hi"}),
        )
        .await;
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("no ACP agent \\\"fake\\\" is configured"), "{body}");
    for (agent, source) in [("../fake", "acp"), ("fake", "claude")] {
        let (status, body) = server
            .json(
                "POST",
                "/api/sessions/new",
                &json!({"source": source, "acpAgent": agent, "cwd": workdir, "text": "hi"}),
            )
            .await;
        assert_eq!(status, 400, "{agent} on {source}: {body}");
    }

    // So is an executable that is not there.
    let (status, _) = server
        .json(
            "PUT",
            "/api/acp/agents/missing",
            &json!({"name": "Missing agent", "command": home.path().join("no-such-agent").to_string_lossy()}),
        )
        .await;
    assert_eq!(status, 200);
    let (status, body) = server
        .json(
            "POST",
            "/api/sessions/new",
            &json!({"source": "acp", "acpAgent": "missing", "cwd": workdir, "text": "hi"}),
        )
        .await;
    assert_ne!(status, 200, "{body}");
    assert!(body.contains("Missing agent"), "{body}");

    // Settings the agent does not have are not silently dropped.
    let program = install_fake(home.path());
    configure(&server, &program).await;
    let (status, body) = server
        .json(
            "POST",
            "/api/sessions/new",
            &json!({
                "source": "acp",
                "acpAgent": "fake",
                "cwd": workdir,
                "text": "hi",
                "accountId": "00000000-0000-4000-8000-000000000000"
            }),
        )
        .await;
    assert_ne!(status, 200, "{body}");
    assert!(calls(&workdir).is_empty(), "nothing was started");

    // And an environment block that would move the child is refused.
    let (status, _) = server.json("PUT", "/api/acp/agents/fake", &json!({"env": "PATH=/tmp"})).await;
    assert_eq!(status, 400);
    server.stop().await;
}

#[tokio::test]
async fn models_and_efforts_come_from_the_agent_and_are_set_before_the_turn() {
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake(home.path());
    let workdir = home.path().join("work");
    std::fs::create_dir_all(&workdir).expect("workdir");
    // A probe runs in a scratch directory that is gone afterwards, so the
    // stand-in logs where the test can read it.
    let log = home.path().join("probe-calls.jsonl");
    let server = TestServer::start_at(home.path(), None).await;
    let (status, body) = server
        .json(
            "PUT",
            "/api/acp/agents/fake",
            &json!({
                "command": program.to_string_lossy(),
                "args": ["--acp", "--stdio"],
                "env": format!("FAKE_AGENT_LOG={}", log.display()),
            }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let log_calls = || -> Vec<String> {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .map(|line| {
                serde_json::from_str::<Value>(line).expect("call")["method"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string()
            })
            .collect()
    };

    // A list is always some agent's.
    let (status, body) = server.get("/api/models?source=acp").await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body).expect("a JSON refusal"),
        json!({"error": "acpAgent names the ACP agent to list models for"})
    );
    // The list is the agent's own, read by a probe that leaves no session behind.
    let models = server.get_json("/api/models?source=acp&acpAgent=fake").await;
    assert_eq!(models["source"], "cache", "{models:#}");
    let ids: Vec<&str> = models["models"].as_array().unwrap().iter().map(|m| m["id"].as_str().unwrap()).collect();
    assert_eq!(ids, vec!["fake:small", "openrouter:vendor/big"]);
    assert_eq!(models["models"][1]["label"], "Big");
    assert_eq!(models["models"][0]["efforts"], json!(["auto", "low", "high"]));
    assert_eq!(models["models"][0]["defaultEffort"], "auto");
    assert_eq!(
        log_calls(),
        vec!["initialize", "session/new", "session/close"],
        "the probe closes what it opened"
    );

    // Asked again, it is remembered rather than probed.
    server.get_json("/api/models?source=acp&acpAgent=fake").await;
    assert_eq!(log_calls().iter().filter(|m| *m == "initialize").count(), 1);

    // A start that picks both sets both, before the turn.
    let (status, body) = server
        .json(
            "POST",
            "/api/sessions/new",
            &json!({"source": "acp", "acpAgent": "fake", "cwd": workdir, "text": "hi", "model": "openrouter:vendor/big", "effort": "high"}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let id = serde_json::from_str::<Value>(&body).expect("json")["id"]
        .as_str()
        .expect("id")
        .to_string();
    let detail = wait_for(&server, &id, "the first turn", finished).await;
    assert_eq!(detail["injection"]["state"], "ok", "{detail:#}");
    assert_eq!(detail["cliChoice"]["model"], "openrouter:vendor/big");
    assert_eq!(detail["cliChoice"]["effort"], "high");
    let turn: Vec<(String, String)> = log_calls()
        .into_iter()
        .skip(3)
        .zip(
            std::fs::read_to_string(&log)
                .unwrap()
                .lines()
                .skip(3)
                .map(|line| {
                    let call: Value = serde_json::from_str(line).unwrap();
                    call["params"]["configId"].as_str().unwrap_or_default().to_string()
                })
                .collect::<Vec<_>>(),
        )
        .collect();
    let methods: Vec<&str> = turn.iter().map(|(method, _)| method.as_str()).collect();
    assert_eq!(
        methods,
        vec![
            "initialize",
            "session/new",
            "session/set_config_option",
            "session/set_config_option",
            "session/prompt"
        ]
    );
    assert_eq!((turn[2].1.as_str(), turn[3].1.as_str()), ("model", "reasoning_effort"));

    // Only what changed is set again.
    let before = log_calls().len();
    server
        .json(
            "POST",
            &format!("/api/sessions/acp/{id}/message"),
            &json!({"text": "again", "model": "openrouter:vendor/big", "effort": "low"}),
        )
        .await;
    // A detail reads the session's state, the choice with it, before its
    // items: one answer can carry this turn's items and the first turn's end.
    // Once this turn's items are in, a later answer's state is this turn's.
    wait_for(&server, &id, "the second turn's items", |d| texts(d).len() == 10).await;
    let detail = wait_for(&server, &id, "the second turn", finished).await;
    assert_eq!(detail["cliChoice"]["effort"], "low");
    assert_eq!(log_calls()[before..], ["session/set_config_option", "session/prompt"]);
    let configured: Vec<String> = std::fs::read_to_string(home.path().join("agent-stdin.jsonl"))
        .expect("the agents' input")
        .lines()
        .filter(|line| line.contains("session/set_config_option") || line.contains("session/close"))
        .map(str::to_owned)
        .collect();
    // As the agent reads them: the probe's close, then each option set.
    assert_eq!(
        configured,
        [
            r#"{"jsonrpc":"2.0","id":"droppen-3","method":"session/close","params":{"sessionId":"f00dfeed0123456789abcdef01234567"}}"#,
            r#"{"jsonrpc":"2.0","id":"droppen-3","method":"session/set_config_option","params":{"sessionId":"f00dfeed0123456789abcdef01234567","configId":"model","value":"openrouter:vendor/big"}}"#,
            r#"{"jsonrpc":"2.0","id":"droppen-4","method":"session/set_config_option","params":{"sessionId":"f00dfeed0123456789abcdef01234567","configId":"reasoning_effort","value":"high"}}"#,
            r#"{"jsonrpc":"2.0","id":"droppen-6","method":"session/set_config_option","params":{"sessionId":"f00dfeed0123456789abcdef01234567","configId":"reasoning_effort","value":"low"}}"#,
        ]
    );
    // A switched session is nobody else's default: a new one still starts on the agent's.
    let models = server.get_json("/api/models?source=acp&acpAgent=fake").await;
    assert_eq!(models["models"][0]["defaultEffort"], "auto", "{models:#}");

    // What the agent does not offer is refused before anything is sent.
    let before = log_calls().len();
    let (status, body) = server
        .json(
            "POST",
            &format!("/api/sessions/acp/{id}/message"),
            &json!({"text": "x", "model": "not-a-model"}),
        )
        .await;
    assert_ne!(status, 200, "{body}");
    assert!(body.contains("not-a-model"), "{body}");
    let (status, body) = server
        .json(
            "POST",
            &format!("/api/sessions/acp/{id}/message"),
            &json!({"text": "x", "permission": "no-such-mode"}),
        )
        .await;
    assert_ne!(status, 200, "{body}");
    assert!(body.contains("no-such-mode"), "{body}");
    assert_eq!(log_calls().len(), before);

    // New settings may mean another configuration: the next list is probed afresh.
    server
        .json(
            "PUT",
            "/api/acp/agents/fake",
            &json!({"env": format!("FAKE_AGENT_LOG={}\nFAKE_AGENT_MARK=changed", log.display())}),
        )
        .await;
    let initializes = log_calls().iter().filter(|m| *m == "initialize").count();
    server.get_json("/api/models?source=acp&acpAgent=fake").await;
    assert_eq!(log_calls().iter().filter(|m| *m == "initialize").count(), initializes + 1);
    server.stop().await;
}

/// What the stand-in was sent in `workdir`, as `(method, mark)` pairs.
fn marked_calls(workdir: &Path) -> Vec<(String, String)> {
    calls(workdir)
        .into_iter()
        .map(|call| {
            (
                call["method"].as_str().unwrap_or_default().to_string(),
                call["mark"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

fn workdirs(home: &Path, names: &[&str]) -> Vec<PathBuf> {
    names
        .iter()
        .map(|name| {
            let dir = home.join(name);
            std::fs::create_dir_all(&dir).expect("workdir");
            dir
        })
        .collect()
}

#[tokio::test]
async fn two_agents_run_at_once_and_their_sessions_never_collide() {
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake(home.path());
    let dirs = workdirs(home.path(), &["work-one", "work-two"]);
    let server = TestServer::start_at(home.path(), None).await;
    configure_as(&server, "one", &program, "mark-one").await;
    configure_as(&server, "two", &program, "mark-two").await;

    let agents = server.get_json("/api/acp/agents").await;
    let ids: Vec<&str> = agents["agents"].as_array().unwrap().iter().map(|agent| agent["id"].as_str().unwrap()).collect();
    assert_eq!(ids, vec!["one", "two"], "{agents:#}");

    // Both agents name their session `SESSION`; this server tells them apart.
    let first = start(&server, "one", &dirs[0], "hello one").await;
    let second = start(&server, "two", &dirs[1], "hello two").await;
    assert_ne!(first, second);
    for (id, agent) in [(&first, "one"), (&second, "two")] {
        assert_eq!(header(&server, agent, id)["agentSessionId"], json!(SESSION));
        let detail = wait_for(&server, id, "the first turn", finished).await;
        assert_eq!(detail["summary"]["acpAgent"], agent, "{detail:#}");
        assert_eq!(texts(&detail)[0], item("user", "text", &format!("hello {agent}")), "each session is its own");
    }
    let list = server.get_json("/api/sessions?source=acp").await;
    let mut rows: Vec<(String, String)> = list["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| (row["id"].as_str().unwrap().to_string(), row["acpAgent"].as_str().unwrap().to_string()))
        .collect();
    rows.sort();
    let mut expected = vec![(first.clone(), "one".to_string()), (second.clone(), "two".to_string())];
    expected.sort();
    assert_eq!(rows, expected, "{list:#}");

    // Each agent ran with its own environment, one process each.
    assert!(marked_calls(&dirs[0]).iter().all(|(_, mark)| mark == "mark-one"));
    assert!(marked_calls(&dirs[1]).iter().all(|(_, mark)| mark == "mark-two"));

    // A second message reaches the session it was sent to, and only that one.
    let (status, body) = server
        .json("POST", &format!("/api/sessions/acp/{second}/message"), &json!({"text": "again two"}))
        .await;
    assert_eq!(status, 200, "{body}");
    let detail = wait_for(&server, &second, "the second turn", |detail| texts(detail).len() == 10 && finished(detail)).await;
    assert_eq!(texts(&detail)[5], item("user", "text", "again two"));
    assert_eq!(texts(&server.get_json(&format!("/api/sessions/acp/{first}")).await).len(), 5);

    // Each agent's model list is asked of that agent.
    for agent in ["one", "two"] {
        let models = server.get_json(&format!("/api/models?source=acp&acpAgent={agent}")).await;
        assert_eq!(models["models"].as_array().map(Vec::len), Some(2), "{agent}: {models:#}");
    }
    server.stop().await;
}

#[tokio::test]
async fn old_sessions_keep_their_agent_and_are_reopened_with_it() {
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake(home.path());
    let dirs = workdirs(home.path(), &["work-one", "work-two"]);
    let server = TestServer::start_at(home.path(), None).await;
    configure_as(&server, "one", &program, "mark-one").await;
    let old = start(&server, "one", &dirs[0], "an old session").await;
    wait_for(&server, &old, "the old turn", finished).await;

    // The user moves on to another agent, and changes the first one too.
    configure_as(&server, "two", &program, "mark-two").await;
    let new = start(&server, "two", &dirs[1], "a new session").await;
    wait_for(&server, &new, "the new turn", finished).await;
    let (status, body) = server
        .json("PUT", "/api/acp/agents/one", &json!({"name": "Renamed", "env": "FAKE_AGENT_MARK=mark-one-changed"}))
        .await;
    assert_eq!(status, 200, "{body}");

    // A restart loses both processes; the old session still says which agent it
    // ran on, and its next message reopens it there, by the agent's own id.
    server.stop().await;
    let server = TestServer::start_at(home.path(), None).await;
    let row = server.get_json(&format!("/api/sessions/acp/{old}")).await;
    assert_eq!(row["summary"]["acpAgent"], "one", "{row:#}");
    assert_eq!(row["canSend"], true, "{row:#}");
    let (status, body) = server
        .json("POST", &format!("/api/sessions/acp/{old}/message"), &json!({"text": "still you?"}))
        .await;
    assert_eq!(status, 200, "{body}");
    wait_for(&server, &old, "the reopened turn", |detail| texts(detail).len() == 10 && finished(detail)).await;
    let reopened = calls(&dirs[0]).into_iter().filter(|call| call["method"] == "session/load").collect::<Vec<_>>();
    assert_eq!(reopened.len(), 1, "reopened once");
    assert_eq!(reopened[0]["params"]["sessionId"], json!(SESSION));
    assert_eq!(reopened[0]["mark"], "mark-one-changed", "the session's own agent, as it is configured now");
    assert!(
        marked_calls(&dirs[0]).iter().all(|(_, mark)| mark.starts_with("mark-one")),
        "never the other agent: {:?}",
        marked_calls(&dirs[0])
    );
    assert!(marked_calls(&dirs[1]).iter().all(|(_, mark)| mark == "mark-two"));
    let new_row = server.get_json(&format!("/api/sessions/acp/{new}")).await;
    assert_eq!(new_row["summary"]["acpAgent"], "two");
    server.stop().await;
}

#[tokio::test]
async fn a_removed_agents_sessions_stay_listed_and_cannot_be_continued() {
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake(home.path());
    let workdir = workdirs(home.path(), &["work"]).remove(0);
    let server = TestServer::start_at(home.path(), None).await;
    configure_as(&server, "gone", &program, "mark").await;
    let id = start(&server, "gone", &workdir, "before").await;
    wait_for(&server, &id, "the turn", finished).await;

    let (status, body) = server.json("DELETE", "/api/acp/agents/gone", &json!({})).await;
    assert_eq!((status, body.as_str()), (200, r#"{"accepted":true}"#));
    let (status, _) = server.json("DELETE", "/api/acp/agents/gone", &json!({})).await;
    assert_eq!(status, 404, "gone already");
    assert_eq!(server.get_json("/api/acp/agents").await["agents"], json!([]));

    // Still listed, still readable, under the agent it ran on.
    let list = server.get_json("/api/sessions").await;
    let row = list["sessions"].as_array().unwrap().iter().find(|row| row["id"] == json!(id)).expect("still listed");
    assert_eq!(row["acpAgent"], "gone");
    let detail = server.get_json(&format!("/api/sessions/acp/{id}")).await;
    assert_eq!(texts(&detail).len(), 5, "{detail:#}");
    assert_eq!(detail["canSend"], false, "{detail:#}");
    assert!(
        detail["sendBlockReason"].as_str().is_some_and(|reason| reason.contains("no longer configured")),
        "{detail:#}"
    );
    // Nothing is sent to it.
    let (status, body) = server
        .json("POST", &format!("/api/sessions/acp/{id}/message"), &json!({"text": "after"}))
        .await;
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("no longer configured"), "{body}");
    assert_eq!(calls(&workdir).iter().filter(|call| call["method"] == "session/prompt").count(), 1);
    let models = server.get_json("/api/models?source=acp&acpAgent=gone").await;
    assert_eq!((models["models"].clone(), models["source"].clone()), (json!([]), json!("fallback")));

    // Configured again under its id, the agent picks its sessions back up, in
    // a process of the agent as it is configured now.
    configure_as(&server, "gone", &program, "mark-again").await;
    assert_eq!(server.get_json(&format!("/api/sessions/acp/{id}")).await["canSend"], true);
    let (status, body) = server
        .json("POST", &format!("/api/sessions/acp/{id}/message"), &json!({"text": "back"}))
        .await;
    assert_eq!(status, 200, "{body}");
    wait_for(&server, &id, "the turn after", |detail| texts(detail).len() == 10 && finished(detail)).await;
    assert_eq!(
        marked_calls(&workdir)[3..],
        ["initialize", "session/load", "session/prompt"].map(|method| (method.to_string(), "mark-again".to_string()))
    );

    // And a session of a removed agent can still be put away.
    let (status, _) = server.json("DELETE", "/api/acp/agents/gone", &json!({})).await;
    assert_eq!(status, 200);
    let (status, body) = server.json("POST", &format!("/api/sessions/acp/{id}/archive"), &json!({})).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(server.get_json("/api/sessions?source=acp").await["sessions"], json!([]));
    server.stop().await;
}

#[tokio::test]
async fn the_agent_routes_report_names_never_values() {
    let home = tempfile::tempdir().expect("tempdir");
    let server = TestServer::start_at(home.path(), None).await;

    // Nothing runs until it is added; the built-ins are offered.
    let listed = server.get_json("/api/acp/agents").await;
    assert_eq!(listed["agents"], json!([]));
    let bub = listed["presets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|preset| preset["id"] == "bub")
        .cloned()
        .expect("a built-in");
    assert_eq!((bub["command"].clone(), bub["args"].clone()), (json!("bub"), json!(["acp"])));

    // A built-in added with only its variables is its description, and the
    // values never come back.
    let (status, body) = server
        .json("PUT", "/api/acp/agents/bub", &json!({"env": "BUB_API_KEY=secret-value\nBUB_MODEL=x"}))
        .await;
    assert_eq!(status, 200, "{body}");
    let added: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        (&added["name"], &added["command"], &added["args"], &added["envNames"]),
        (&bub["name"], &json!("bub"), &json!(["acp"]), &json!(["BUB_API_KEY", "BUB_MODEL"]))
    );
    assert_eq!(added["homepage"], bub["homepage"]);
    let (_, listed) = server.get("/api/acp/agents").await;
    assert!(!body.contains("secret-value") && !listed.contains("secret-value"), "{body} {listed}");

    // What cannot be an agent, or would move its child, is refused.
    for (path, patch) in [
        ("/api/acp/agents/Not_A_Slug", json!({"command": "/x"})),
        ("/api/acp/agents/-x", json!({"command": "/x"})),
        ("/api/acp/agents/new-one", json!({"name": "no executable"})),
        ("/api/acp/agents/bub", json!({"env": "PATH=/tmp"})),
        ("/api/acp/agents/bub", json!({"env": "LD_PRELOAD=/x.so"})),
        ("/api/acp/agents/bub", json!({"command": "a\nb"})),
    ] {
        let (status, body) = server.json("PUT", path, &patch).await;
        assert_eq!(status, 400, "{path} {patch}: {body}");
    }
    let (status, _) = server.json("DELETE", "/api/acp/agents/nobody", &json!({})).await;
    assert_eq!(status, 404);
    let (status, _) = server.get("/api/acp/settings").await;
    assert_ne!(status, 200, "the single-agent route is gone");
    server.stop().await;
}

#[tokio::test]
async fn a_check_says_what_the_agent_is_and_why_it_cannot_start() {
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake(home.path());
    let server = TestServer::start_at(home.path(), None).await;

    // A ready agent: what it says it is and can do, and where it was found.
    configure_as(&server, "ready", &program, "mark").await;
    let (status, body) = server.json("POST", "/api/acp/agents/ready/check", &json!({})).await;
    assert_eq!(status, 200, "{body}");
    let check: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(check["state"], "ready", "{check:#}");
    assert_eq!(check["resolvedPath"], json!(program.to_string_lossy()));
    assert_eq!(check["protocolVersion"], 1);
    assert_eq!(check["agentInfo"]["version"], "0.1.0");
    assert_eq!(
        (&check["capabilities"]["loadSession"], &check["capabilities"]["image"], &check["capabilities"]["audio"]),
        (&json!(true), &json!(true), &json!(false))
    );
    assert!(check.get("error").is_none(), "{check:#}");
    // Kept with the agent, and nothing was left running or opened.
    let listed = server.get_json("/api/acp/agents").await;
    assert_eq!(listed["agents"][0]["lastCheck"]["state"], "ready", "{listed:#}");

    // What a ready agent says of itself is redacted as its errors are.
    configure_env(&server, "leaky", &program, "FAKE_AGENT_TITLE=leaky-title-secret").await;
    let (status, body) = server.json("POST", "/api/acp/agents/leaky/check", &json!({})).await;
    assert_eq!(status, 200, "{body}");
    let check: Value = serde_json::from_str(&body).unwrap();
    assert_eq!((check["state"].as_str(), check["agentInfo"]["title"].as_str()), (Some("ready"), Some("[redacted]")), "{check:#}");
    assert!(!server.get("/api/acp/agents").await.1.contains("leaky-title-secret"));

    // An executable that is not there: not found, with the PATH it was looked up on.
    let (status, _) = server
        .json("PUT", "/api/acp/agents/missing", &json!({"command": "no-such-agent-anywhere"}))
        .await;
    assert_eq!(status, 200);
    let (_, body) = server.json("POST", "/api/acp/agents/missing/check", &json!({})).await;
    let check: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(check["state"], "not_found", "{check:#}");
    let error = check["error"].as_str().unwrap();
    assert!(error.contains("no-such-agent-anywhere") && error.contains("PATH="), "{error}");

    // One that starts and dies: failed, with what it said, its values taken out.
    let broken = home.path().join("bin").join("broken-agent");
    std::fs::write(&broken, "#!/bin/sh\necho \"cannot load: token $BROKEN_TOKEN\" >&2\nexit 3\n").unwrap();
    std::fs::set_permissions(&broken, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (status, _) = server
        .json(
            "PUT",
            "/api/acp/agents/broken",
            &json!({"command": broken.to_string_lossy(), "env": "BROKEN_TOKEN=tok-very-secret"}),
        )
        .await;
    assert_eq!(status, 200);
    let (_, body) = server.json("POST", "/api/acp/agents/broken/check", &json!({})).await;
    let check: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(check["state"], "failed", "{check:#}");
    let error = check["error"].as_str().unwrap();
    assert!(error.contains("cannot load: token"), "the agent's own words: {error}");
    assert!(!body.contains("tok-very-secret"), "a value never comes back: {body}");
    // The list says how it ended; the check's own route says why, as redacted.
    let listed = server.get_json("/api/acp/agents").await;
    let row = listed["agents"].as_array().unwrap().iter().find(|agent| agent["id"] == "broken").cloned().unwrap();
    assert_eq!(row["lastCheck"]["state"], "failed", "{row:#}");
    assert!(row["lastCheck"].get("error").is_none(), "{row:#}");
    let kept = server.get_json("/api/acp/agents/broken/check").await;
    assert_eq!(kept["error"], check["error"], "{kept:#}");
    assert!(!kept.to_string().contains("tok-very-secret"), "{kept:#}");

    // An edit of the command line forgets what the last check found.
    server
        .json("PUT", "/api/acp/agents/broken", &json!({"command": program.to_string_lossy(), "args": ["--acp", "--stdio"]}))
        .await;
    let listed = server.get_json("/api/acp/agents").await;
    let broken = listed["agents"].as_array().unwrap().iter().find(|agent| agent["id"] == "broken").cloned().unwrap();
    assert_eq!(broken["lastCheck"], Value::Null, "{broken:#}");

    let (status, _) = server.json("POST", "/api/acp/agents/nobody/check", &json!({})).await;
    assert_eq!(status, 404);
    server.stop().await;
}

#[tokio::test]
async fn an_agent_is_not_removed_while_one_of_its_turns_runs() {
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake(home.path());
    let workdir = workdirs(home.path(), &["work"]).remove(0);
    let server = TestServer::start_at(home.path(), None).await;
    configure_as(&server, "busy", &program, "mark").await;
    let id = start(&server, "busy", &workdir, "hello").await;
    wait_for(&server, &id, "the first turn", finished).await;

    // A turn that does not end on its own.
    server
        .json("POST", &format!("/api/sessions/acp/{id}/message"), &json!({"text": "wait for me"}))
        .await;
    wait_for(&server, &id, "the long turn", |detail| detail["injection"]["state"] == "running").await;
    let (status, body) = server.json("DELETE", "/api/acp/agents/busy", &json!({})).await;
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("running a turn"), "{body}");
    assert_eq!(server.get_json("/api/acp/agents").await["agents"][0]["id"], "busy", "still there");

    // Stopped, it can go; its idle process does not hold it back.
    server.json("POST", &format!("/api/sessions/acp/{id}/interrupt"), &json!({})).await;
    wait_for(&server, &id, "the interruption", finished).await;
    let (status, body) = server.json("DELETE", "/api/acp/agents/busy", &json!({})).await;
    assert_eq!(status, 200, "{body}");
    server.stop().await;
}

#[tokio::test]
async fn an_agent_is_not_removed_while_a_session_on_it_starts() {
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake(home.path());
    let workdir = workdirs(home.path(), &["work"]).remove(0);
    let server = TestServer::start_at(home.path(), None).await;
    configure_env(&server, "slow", &program, "FAKE_AGENT_SLOW=session/new=2").await;

    // A removal asked for while the session is being opened is refused: its
    // first message is on its way.
    let starting = start(&server, "slow", &workdir, "wait for me");
    let removing = async {
        common::wait_for("the session to be asked for", Duration::from_secs(20), || was_sent(&workdir, "session/new")).await;
        server.json("DELETE", "/api/acp/agents/slow", &json!({})).await
    };
    let (id, (status, body)) = tokio::join!(starting, removing);
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("running a turn"), "{body}");
    assert_eq!(server.get_json("/api/acp/agents").await["agents"][0]["id"], "slow", "still there");
    // The start is answered once the driver has the message, which it sends
    // next: the session is busy from then on, and its turn runs once sent.
    let detail = server.get_json(&format!("/api/sessions/acp/{id}")).await;
    assert!(
        matches!(detail["summary"]["activity"].as_str(), Some("queued" | "working")),
        "{detail:#}"
    );
    wait_for(&server, &id, "the turn", |detail| detail["injection"]["state"] == "running").await;

    server.json("POST", &format!("/api/sessions/acp/{id}/interrupt"), &json!({})).await;
    wait_for(&server, &id, "the interruption", finished).await;
    let (status, body) = server.json("DELETE", "/api/acp/agents/slow", &json!({})).await;
    assert_eq!(status, 200, "{body}");
    server.stop().await;
}

#[tokio::test]
async fn an_agent_is_not_removed_while_a_message_waits_for_its_turn() {
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake(home.path());
    let workdir = workdirs(home.path(), &["work"]).remove(0);
    let server = TestServer::start_at(home.path(), None).await;
    // The stand-in answers the model switch and then reads nothing for a
    // while, so a prompt too long for the pipe is not taken: the message is
    // off the queue, its model set, and its turn not started.
    configure_env(&server, "slow", &program, "FAKE_AGENT_DEAF=session/set_config_option=3").await;
    let id = start(&server, "slow", &workdir, "hello").await;
    wait_for(&server, &id, "the first turn", finished).await;

    // Longer than a pipe holds, shorter than a message may be.
    let long = "x".repeat(90_000);
    let (status, body) = server
        .json(
            "POST",
            &format!("/api/sessions/acp/{id}/message"),
            &json!({"text": long, "model": "openrouter:vendor/big"}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    common::wait_for("the model switch", Duration::from_secs(20), || was_sent(&workdir, "session/set_config_option")).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let detail = server.get_json(&format!("/api/sessions/acp/{id}")).await;
    assert_eq!(detail["injection"]["state"], "ok", "the last turn, not this one: {detail:#}");
    let (status, body) = server.json("DELETE", "/api/acp/agents/slow", &json!({})).await;
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("message waiting"), "{body}");

    let replies = |detail: &Value| texts(detail).iter().filter(|(_, _, text)| text == "Hello from the agent").count();
    wait_for(&server, &id, "the second turn", |detail| replies(detail) == 2 && finished(detail)).await;
    let (status, body) = server.json("DELETE", "/api/acp/agents/slow", &json!({})).await;
    assert_eq!(status, 200, "{body}");
    server.stop().await;
}

/// A message queued behind a turn can be taken back from its row, and cannot be
/// steered in: the agent takes the next message only when the turn in flight
/// ends. Taken back, it never reaches the agent.
#[tokio::test]
async fn a_queued_message_can_be_dropped_and_not_steered() {
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake(home.path());
    let workdir = workdirs(home.path(), &["work"]).remove(0);
    let server = TestServer::start_at(home.path(), None).await;
    configure(&server, &program).await;
    let id = start(&server, "fake", &workdir, "hello").await;
    wait_for(&server, &id, "the first turn", finished).await;
    let (status, body) = server
        .json("POST", &format!("/api/sessions/acp/{id}/message"), &json!({"text": "wait for me"}))
        .await;
    assert_eq!(status, 200, "{body}");
    wait_for(&server, &id, "the long turn to stream", |detail| {
        texts(detail).last().is_some_and(|last| last.2 == "Working on it")
    })
    .await;

    let (status, body) = server
        .json("POST", &format!("/api/sessions/acp/{id}/message"), &json!({"text": "never sent"}))
        .await;
    assert_eq!(status, 200, "{body}");
    let queued = wait_for(&server, &id, "the message to queue", |detail| detail["summary"]["resident"]["queued"] == 1).await;
    let qid = queued["summary"]["resident"]["queuedMessages"][0]["id"].as_str().expect("a queue id").to_string();
    let queue = format!("/api/sessions/acp/{id}/queue/{qid}");

    let (status, body) = server.json("POST", &format!("{queue}/steer"), &json!({})).await;
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("takes the next message when the turn in flight ends"), "{body}");
    let (status, body) = server.json("DELETE", &queue, &json!({})).await;
    assert_eq!(status, 200, "{body}");
    wait_for(&server, &id, "the queue to empty", |detail| detail["summary"]["resident"]["queued"] == 0).await;

    let (status, body) = server.json("POST", &format!("/api/sessions/acp/{id}/interrupt"), &json!({})).await;
    assert_eq!(status, 200, "{body}");
    wait_for(&server, &id, "the interruption", finished).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let prompts: Vec<String> = calls(&workdir)
        .into_iter()
        .filter(|call| call["method"] == "session/prompt")
        .map(|call| call["params"]["prompt"][0]["text"].as_str().unwrap_or_default().to_string())
        .collect();
    assert_eq!(prompts, ["hello", "wait for me"], "the dropped message never reached the agent");
    server.stop().await;
}

#[tokio::test]
async fn a_changed_command_line_or_environment_reaches_the_next_process() {
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake(home.path());
    let workdir = workdirs(home.path(), &["work"]).remove(0);
    let server = TestServer::start_at(home.path(), None).await;
    configure_as(&server, "fake", &program, "mark-one").await;
    let id = start(&server, "fake", &workdir, "hello").await;
    wait_for(&server, &id, "the first turn", finished).await;

    // Another environment: the idle process ends, and the next message starts
    // the agent with the new one, reopening the session.
    let (status, body) = server.json("PUT", "/api/acp/agents/fake", &json!({"env": "FAKE_AGENT_MARK=mark-two"})).await;
    assert_eq!(status, 200, "{body}");
    let send = |text: &'static str| {
        let server = &server;
        let id = id.clone();
        async move {
            let (status, body) = server.json("POST", &format!("/api/sessions/acp/{id}/message"), &json!({ "text": text })).await;
            assert_eq!(status, 200, "{body}");
        }
    };
    send("again").await;
    wait_for(&server, &id, "the second turn", |detail| texts(detail).len() == 10 && finished(detail)).await;
    let pair = |method: &str, mark: &str| (method.to_string(), mark.to_string());
    assert_eq!(
        marked_calls(&workdir)[3..],
        [pair("initialize", "mark-two"), pair("session/load", "mark-two"), pair("session/prompt", "mark-two")]
    );

    // A new name is the same process: it is kept.
    let (status, body) = server.json("PUT", "/api/acp/agents/fake", &json!({"name": "Renamed"})).await;
    assert_eq!(status, 200, "{body}");
    send("third").await;
    wait_for(&server, &id, "the third turn", |detail| texts(detail).len() == 15 && finished(detail)).await;
    assert_eq!(marked_calls(&workdir)[6..], [pair("session/prompt", "mark-two")]);

    // A busy one runs what it had when the edit came, where it started, and
    // takes nothing more; it ends after that.
    let replies = |n: usize| {
        move |detail: &Value| texts(detail).iter().filter(|(_, _, text)| text == "Hello from the agent").count() == n && finished(detail)
    };
    send("wait for me").await;
    wait_for(&server, &id, "the long turn", |detail| detail["injection"]["state"] == "running").await;
    send("queued before the edit").await;
    let (status, body) = server.json("PUT", "/api/acp/agents/fake", &json!({"env": "FAKE_AGENT_MARK=mark-three"})).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(server.get_json(&format!("/api/sessions/acp/{id}")).await["injection"]["state"], "running", "not cut short");
    let (status, body) = server
        .json("POST", &format!("/api/sessions/acp/{id}/message"), &json!({"text": "after the edit"}))
        .await;
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("restarts with its new settings after this turn"), "{body}");
    server.json("POST", &format!("/api/sessions/acp/{id}/interrupt"), &json!({})).await;
    wait_for(&server, &id, "the queued turn", replies(4)).await;
    send("fourth").await;
    wait_for(&server, &id, "the fourth turn", replies(5)).await;
    let calls = marked_calls(&workdir);
    assert_eq!(
        calls[7..10],
        [pair("session/prompt", "mark-two"), pair("session/cancel", "mark-two"), pair("session/prompt", "mark-two")],
        "the long turn and the message queued before the edit ran where they started"
    );
    assert_eq!(
        calls[calls.len() - 3..],
        [pair("initialize", "mark-three"), pair("session/load", "mark-three"), pair("session/prompt", "mark-three")]
    );
    server.stop().await;
}

/// A model's id goes back to the agent as it is, so the list leaves out one
/// that looks like a key rather than show it altered, and says how many it
/// left out. One that only contains the value of one of the agent's
/// variables — as an id names its provider — is listed.
#[tokio::test]
async fn a_model_is_left_out_only_when_its_id_looks_like_a_key() {
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake(home.path());
    let workdir = workdirs(home.path(), &["work"]).remove(0);
    let server = TestServer::start_at(home.path(), None).await;
    configure_env(&server, "fake", &program, "FAKE_AGENT_MARK=openrouter\nFAKE_AGENT_FIRST_MODEL=sk-ant-model-like-a-key").await;

    let models = server.get_json("/api/models?source=acp&acpAgent=fake").await;
    let ids: Vec<&str> = models["models"].as_array().unwrap().iter().map(|m| m["id"].as_str().unwrap()).collect();
    assert_eq!(ids, vec!["fake:small", "openrouter:vendor/big"], "{models:#}");
    assert_eq!(models["hidden"], 1, "{models:#}");

    // A session that runs on it does not write it down either.
    let id = start(&server, "fake", &workdir, "hi").await;
    let detail = wait_for(&server, &id, "the turn", finished).await;
    assert_eq!(detail["cliChoice"]["effort"], "auto", "{detail:#}");
    assert!(detail["cliChoice"]["model"].is_null(), "{detail:#}");
    let file = droppen_provider_acp::sessions::AcpTranscripts::of(&server.paths).dir().join("fake").join(format!("{id}.jsonl"));
    assert!(!std::fs::read_to_string(file).unwrap().contains("sk-ant-model-like-a-key"));

    // An agent whose models all show says nothing of hidden ones.
    configure_env(&server, "plain", &program, "").await;
    let models = server.get_json("/api/models?source=acp&acpAgent=plain").await;
    assert!(models.get("hidden").is_none(), "{models:#}");
    server.stop().await;
}

#[tokio::test]
async fn the_built_in_agents_say_whether_their_executable_is_on_path() {
    let home = tempfile::tempdir().expect("tempdir");
    let server = TestServer::start_at(home.path(), None).await;
    let listed = server.get_json("/api/acp/agents").await;
    for preset in listed["presets"].as_array().unwrap() {
        assert!(preset["onPath"].is_boolean(), "{preset:#}");
    }
    server.stop().await;
}

#[tokio::test]
async fn permission_modes_are_advertised_applied_switched_and_validated() {
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake(home.path());
    let dirs = workdirs(home.path(), &["work-modes", "work-nomodes"]);
    let server = TestServer::start_at(home.path(), None).await;
    configure(&server, &program).await;

    // `/api/models` advertises permission modes and their default from `configOptions`.
    let models = server.get_json("/api/models?source=acp&acpAgent=fake").await;
    assert_eq!(
        models["permissions"],
        json!([
            {"id": "default", "label": "Default"},
            {"id": "accept-edits", "label": "Accept edits"},
            {"id": "auto", "label": "Auto"},
            {"id": "plan", "label": "Plan"},
        ]),
        "{models:#}"
    );
    assert_eq!(models["defaultPermission"], "default", "{models:#}");

    // Starting a session with `permission` applies it via `session/set_config_option`.
    let (status, body) = server
        .json(
            "POST",
            "/api/sessions/new",
            &json!({"source": "acp", "acpAgent": "fake", "cwd": dirs[0], "text": "hi", "permission": "accept-edits"}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let id = serde_json::from_str::<Value>(&body).expect("json")["id"].as_str().expect("id").to_string();
    let detail = wait_for(&server, &id, "first turn", finished).await;
    assert_eq!(detail["injection"]["state"], "ok", "{detail:#}");
    assert_eq!(detail["cliChoice"]["permission"], "accept-edits", "{detail:#}");
    let set_calls: Vec<Value> = calls(&dirs[0])
        .into_iter()
        .filter(|c| c["method"] == "session/set_config_option")
        .collect();
    assert_eq!(set_calls.len(), 1, "{set_calls:#?}");
    assert_eq!(set_calls[0]["params"]["configId"], "mode");
    assert_eq!(set_calls[0]["params"]["value"], "accept-edits");

    // Switching permission on a follow-up message sends `session/set_config_option` and updates `cliChoice`.
    let (status, body) = server
        .json(
            "POST",
            &format!("/api/sessions/acp/{id}/message"),
            &json!({"text": "plan it", "permission": "plan"}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    wait_for(&server, &id, "second turn items", |d| texts(d).len() == 10).await;
    let detail = wait_for(&server, &id, "second turn", finished).await;
    assert_eq!(detail["cliChoice"]["permission"], "plan", "{detail:#}");
    let set_calls: Vec<Value> = calls(&dirs[0])
        .into_iter()
        .filter(|c| c["method"] == "session/set_config_option")
        .collect();
    assert_eq!(set_calls.len(), 2, "{set_calls:#?}");
    assert_eq!(set_calls[1]["params"]["configId"], "mode");
    assert_eq!(set_calls[1]["params"]["value"], "plan");

    // Repeating the same permission does not call `session/set_config_option` again.
    let (status, body) = server
        .json(
            "POST",
            &format!("/api/sessions/acp/{id}/message"),
            &json!({"text": "stay in plan", "permission": "plan"}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    wait_for(&server, &id, "third turn items", |d| texts(d).len() == 15).await;
    wait_for(&server, &id, "third turn", finished).await;
    let set_calls_after = calls(&dirs[0])
        .into_iter()
        .filter(|c| c["method"] == "session/set_config_option")
        .count();
    assert_eq!(set_calls_after, 2);

    // Unknown permission mode is refused before touching the agent.
    let before = calls(&dirs[0]).len();
    let (status, body) = server
        .json(
            "POST",
            &format!("/api/sessions/acp/{id}/message"),
            &json!({"text": "nope", "permission": "unknown-mode"}),
        )
        .await;
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("unknown-mode"), "{body}");
    assert_eq!(calls(&dirs[0]).len(), before);

    // An agent publishing no modes omits `permissions`/`defaultPermission` and refuses `permission`.
    configure_env(&server, "nomodes", &program, "FAKE_AGENT_NO_MODES=1").await;
    let models = server.get_json("/api/models?source=acp&acpAgent=nomodes").await;
    assert!(models.get("permissions").is_none(), "{models:#}");
    assert!(models.get("defaultPermission").is_none(), "{models:#}");

    let (status, body) = server
        .json(
            "POST",
            "/api/sessions/new",
            &json!({"source": "acp", "acpAgent": "nomodes", "cwd": dirs[1], "text": "hi", "permission": "auto"}),
        )
        .await;
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("offers no permission mode"), "{body}");
    assert!(calls(&dirs[1]).is_empty(), "nothing was started");

    let nomodes_id = start(&server, "nomodes", &dirs[1], "plain turn").await;
    let detail = wait_for(&server, &nomodes_id, "no-modes turn", finished).await;
    assert!(detail["cliChoice"]["permission"].is_null(), "{detail:#}");

    server.stop().await;
}

#[tokio::test]
async fn legacy_modes_agent_switches_via_session_set_mode() {
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake(home.path());
    let workdir = workdirs(home.path(), &["work-legacy"]).remove(0);
    let server = TestServer::start_at(home.path(), None).await;
    configure_env(&server, "legacy", &program, "FAKE_AGENT_LEGACY_MODES=1").await;

    let models = server.get_json("/api/models?source=acp&acpAgent=legacy").await;
    assert_eq!(
        models["permissions"],
        json!([
            {"id": "default", "label": "Default"},
            {"id": "accept-edits", "label": "Accept edits"},
            {"id": "auto", "label": "Auto"},
            {"id": "plan", "label": "Plan"},
        ]),
        "{models:#}"
    );
    assert_eq!(models["defaultPermission"], "default", "{models:#}");

    let (status, body) = server
        .json(
            "POST",
            "/api/sessions/new",
            &json!({"source": "acp", "acpAgent": "legacy", "cwd": workdir, "text": "hi", "permission": "auto"}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let id = serde_json::from_str::<Value>(&body).expect("json")["id"].as_str().expect("id").to_string();
    let detail = wait_for(&server, &id, "first legacy turn", finished).await;
    assert_eq!(detail["injection"]["state"], "ok", "{detail:#}");
    assert_eq!(detail["cliChoice"]["permission"], "auto", "{detail:#}");

    let (status, body) = server
        .json(
            "POST",
            &format!("/api/sessions/acp/{id}/message"),
            &json!({"text": "switch", "permission": "plan"}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    wait_for(&server, &id, "second legacy turn items", |d| texts(d).len() == 10).await;
    let detail = wait_for(&server, &id, "second legacy turn", finished).await;
    assert_eq!(detail["cliChoice"]["permission"], "plan", "{detail:#}");

    let sent = calls(&workdir);
    assert!(
        !sent.iter().any(|c| c["method"] == "session/set_config_option"),
        "legacy modes must not call session/set_config_option: {sent:#?}"
    );
    let mode_calls: Vec<&Value> = sent.iter().filter(|c| c["method"] == "session/set_mode").collect();
    assert_eq!(mode_calls.len(), 2, "{mode_calls:#?}");
    assert_eq!(mode_calls[0]["params"], json!({"sessionId": SESSION, "modeId": "auto"}));
    assert_eq!(mode_calls[1]["params"], json!({"sessionId": SESSION, "modeId": "plan"}));

    // Unknown mode refused upfront.
    let before = calls(&workdir).len();
    let (status, body) = server
        .json(
            "POST",
            &format!("/api/sessions/acp/{id}/message"),
            &json!({"text": "bad", "permission": "nope"}),
        )
        .await;
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("nope"), "{body}");
    assert_eq!(calls(&workdir).len(), before);

    server.stop().await;
}

/// Two ACP sessions discover each other, exchange a `<cross-session-message>`
/// turn, and read trimmed transcripts over the loopback agent bus using the
/// stateless `rha1` token injected into `session/new`'s `mcpServers`.
#[tokio::test]
async fn two_acp_sessions_discover_and_message_each_other_through_the_agent_bus() {
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake(home.path());
    let mut dirs = workdirs(home.path(), &["work-a", "work-b"]);
    let work_a = dirs.remove(0);
    let work_b = dirs.remove(0);

    let server = TestServer::start_at(home.path(), None).await;
    configure(&server, &program).await;

    let id_a = start(&server, "fake", &work_a, "alpha task").await;
    wait_for(&server, &id_a, "alpha first turn", finished).await;
    let id_b = start(&server, "fake", &work_b, "beta task").await;
    wait_for(&server, &id_b, "beta first turn", finished).await;

    let new_a = calls(&work_a)
        .into_iter()
        .find(|c| c["method"] == "session/new")
        .expect("session/new for alpha");
    let mcp = &new_a["params"]["mcpServers"][0];
    assert_eq!(mcp["name"], "droppen-agents");
    let env = mcp["env"].as_array().expect("env array");
    let base_url = env
        .iter()
        .find(|e| e["name"] == "DROPPEN_AGENTS_URL")
        .and_then(|e| e["value"].as_str())
        .expect("DROPPEN_AGENTS_URL")
        .to_string();
    let token_a = env
        .iter()
        .find(|e| e["name"] == "DROPPEN_AGENTS_TOKEN")
        .and_then(|e| e["value"].as_str())
        .expect("DROPPEN_AGENTS_TOKEN")
        .to_string();
    assert!(token_a.starts_with("rha1."), "{token_a}");

    let http = reqwest::Client::builder().no_proxy().build().expect("a client");

    // Even with server auth off, `/api/agents` requires a verified `AgentsGrant`,
    // and a `rhn1` notify token minted from the same secret is never accepted.
    assert_eq!(http.get(format!("{base_url}/api/agents")).send().await.expect("get").status(), 401);
    let secret = droppen_notify::notify::store::read_secret(&server.paths)
        .await
        .expect("secret minted with rha1 token");
    let notify_token = droppen_notify::notify::token::mint(&secret, "default", &format!("acp/{id_a}"));
    assert_eq!(
        http.get(format!("{base_url}/api/agents"))
            .bearer_auth(&notify_token)
            .send()
            .await
            .expect("get")
            .status(),
        401
    );

    // Listing peers returns beta and excludes alpha from `agents` while naming
    // alpha in `self`.
    let list_resp = http
        .get(format!("{base_url}/api/agents"))
        .bearer_auth(&token_a)
        .send()
        .await
        .expect("list");
    assert_eq!(list_resp.status(), 200);
    let listed: Value = list_resp.json().await.expect("json");
    assert_eq!(listed["self"]["ref"], format!("acp/{id_a}"), "{listed:#}");
    let peers = listed["agents"].as_array().expect("agents array");
    assert!(peers.iter().all(|p| p["ref"] != format!("acp/{id_a}")), "self excluded");
    let beta_peer = peers
        .iter()
        .find(|p| p["ref"] == format!("acp/{id_b}"))
        .unwrap_or_else(|| panic!("beta not in peers: {listed:#}"));
    assert_eq!(beta_peer["canReceive"], true);

    // A session cannot address itself, and sending to a peer delivers the
    // `<cross-session-message>` envelope as an ordinary turn on beta.
    let self_send = http
        .post(format!("{base_url}/api/agents/send"))
        .bearer_auth(&token_a)
        .json(&json!({ "target": format!("acp/{id_a}"), "message": "talking to myself" }))
        .send()
        .await
        .expect("self send");
    assert_eq!(self_send.status(), 400);

    let before_b = texts(&server.get_json(&format!("/api/sessions/acp/{id_b}")).await).len();
    let send_resp = http
        .post(format!("{base_url}/api/agents/send"))
        .bearer_auth(&token_a)
        .json(&json!({ "target": format!("acp/{id_b}"), "message": "please inspect auth.rs" }))
        .send()
        .await
        .expect("send");
    assert_eq!(send_resp.status(), 200);
    let sent: Value = send_resp.json().await.expect("json");
    assert_eq!(sent["accepted"], true);
    assert_eq!(sent["target"], format!("acp/{id_b}"));
    assert_eq!(sent["hop"], 1);

    wait_for(&server, &id_b, "beta received cross-session message", |detail| {
        texts(detail).len() > before_b && finished(detail)
    })
    .await;

    let beta_prompts: Vec<String> = calls(&work_b)
        .into_iter()
        .filter(|c| c["method"] == "session/prompt")
        .filter_map(|c| c["params"]["prompt"][0]["text"].as_str().map(str::to_string))
        .collect();
    let delivered = beta_prompts.last().expect("delivered prompt");
    assert!(
        delivered.starts_with(&format!("<cross-session-message from=\"acp/{id_a}\"")),
        "missing envelope: {delivered}"
    );
    assert!(delivered.contains("hop=\"1\""), "missing hop: {delivered}");
    assert!(delivered.contains("please inspect auth.rs"), "missing body: {delivered}");

    // Reading beta's transcript returns trimmed items and pending-gate flags.
    let tr_resp = http
        .get(format!("{base_url}/api/agents/acp/{id_b}/transcript"))
        .bearer_auth(&token_a)
        .send()
        .await
        .expect("transcript");
    assert_eq!(tr_resp.status(), 200);
    let tr: Value = tr_resp.json().await.expect("json");
    assert_eq!(tr["target"], format!("acp/{id_b}"));
    assert_eq!(tr["pendingPermission"], false);
    assert_eq!(tr["pendingQuestion"], false);
    let items = tr["items"].as_array().expect("items");
    assert!(
        items.iter().any(|i| i["text"].as_str().unwrap_or_default().contains("please inspect auth.rs")),
        "transcript missing delivered message: {tr:#}"
    );

    server.stop().await;

    // With authentication enforced, the stateless `rha1` token still opens
    // `/api/agents` after a restart and never opens `/api/sessions` or `/api/notify`.
    let guarded = TestServer::start_forced_at(home.path()).await;
    let guarded_url = format!("http://127.0.0.1:{}", guarded.addr.port());
    assert_eq!(
        http.get(format!("{guarded_url}/api/agents"))
            .bearer_auth(&token_a)
            .send()
            .await
            .expect("agents")
            .status(),
        200
    );
    assert_eq!(
        http.get(format!("{guarded_url}/api/sessions"))
            .bearer_auth(&token_a)
            .send()
            .await
            .expect("sessions")
            .status(),
        401
    );
    assert_eq!(
        http.post(format!("{guarded_url}/api/notify"))
            .bearer_auth(&token_a)
            .json(&json!({ "title": "hi" }))
            .send()
            .await
            .expect("notify")
            .status(),
        401
    );
    guarded.stop().await;

    // Archiving alpha revokes its eligibility on all three agent-bus routes.
    let unguarded = TestServer::start_at(home.path(), None).await;
    let unguarded_url = format!("http://127.0.0.1:{}", unguarded.addr.port());
    let (status, body) = unguarded.json("POST", &format!("/api/sessions/acp/{id_a}/archive"), &json!({})).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        http.get(format!("{unguarded_url}/api/agents"))
            .bearer_auth(&token_a)
            .send()
            .await
            .expect("archived list")
            .status(),
        403
    );
    assert_eq!(
        http.post(format!("{unguarded_url}/api/agents/send"))
            .bearer_auth(&token_a)
            .json(&json!({ "target": format!("acp/{id_b}"), "message": "ghost" }))
            .send()
            .await
            .expect("archived send")
            .status(),
        403
    );
    assert_eq!(
        http.get(format!("{unguarded_url}/api/agents/acp/{id_b}/transcript"))
            .bearer_auth(&token_a)
            .send()
            .await
            .expect("archived transcript")
            .status(),
        403
    );
    unguarded.stop().await;
}

/// The agent bus's address and the token of the session whose stand-in runs
/// in `workdir`, as its `session/new` handed them to the `droppen-agents`
/// MCP server.
fn agent_bus(workdir: &Path) -> (String, String) {
    let new = calls(workdir).into_iter().find(|call| call["method"] == "session/new").expect("session/new");
    let env = new["params"]["mcpServers"][0]["env"].as_array().expect("env array").clone();
    let value = |name: &str| {
        env.iter()
            .find(|var| var["name"] == name)
            .and_then(|var| var["value"].as_str())
            .unwrap_or_else(|| panic!("{name}"))
            .to_string()
    };
    (value("DROPPEN_AGENTS_URL"), value("DROPPEN_AGENTS_TOKEN"))
}

/// The bodies of the bus messages the stand-in in `workdir` was prompted
/// with, in order; a prompt that is no bus message as it is.
fn prompted(workdir: &Path) -> Vec<String> {
    calls(workdir)
        .into_iter()
        .filter(|call| call["method"] == "session/prompt")
        .map(|call| {
            let text = call["params"]["prompt"][0]["text"].as_str().unwrap_or_default().to_string();
            match text.split_once("\n\n") {
                Some((envelope, body)) if envelope.starts_with("<cross-session-message ") => {
                    body.trim_end_matches("</cross-session-message>").trim().to_string()
                }
                _ => text,
            }
        })
        .collect()
}

/// The regression the queue position exists for: an ACP session takes one
/// queued message per turn, and an interrupt used to leave the new message
/// behind the backlog, so the instructions it replaced ran first.
///
/// Two messages wait behind a turn. A third sent to the head without a stop
/// is listed first and can be withdrawn. A fourth sent to the head with
/// `interrupt` stops the turn and runs next, and the two it jumped then run
/// in the order they were sent. The sender, watching for errors, hears no
/// `failed` about the turn it stopped: only the last turn's end.
#[tokio::test]
async fn an_interrupt_sent_to_the_head_of_an_acp_queue_runs_before_the_backlog() {
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake(home.path());
    let mut dirs = workdirs(home.path(), &["work-a", "work-b"]);
    let work_a = dirs.remove(0);
    let work_b = dirs.remove(0);
    let server = TestServer::start_at(home.path(), None).await;
    configure(&server, &program).await;
    let id_a = start(&server, "fake", &work_a, "alpha task").await;
    wait_for(&server, &id_a, "alpha's first turn", finished).await;
    let id_b = start(&server, "fake", &work_b, "beta task").await;
    wait_for(&server, &id_b, "beta's first turn", finished).await;
    let (bus, token) = agent_bus(&work_a);
    let http = reqwest::Client::builder().no_proxy().build().expect("a client");
    let target = format!("acp/{id_b}");
    let post = |path: &str, body: Value| {
        let request = http.post(format!("{bus}{path}")).bearer_auth(&token).json(&body);
        async move {
            let response = request.send().await.expect("the bus answers");
            let status = response.status();
            let body: Value = response.json().await.expect("json");
            assert_eq!(status, 200, "{body:#}");
            body
        }
    };
    let queue = || {
        let request = http.get(format!("{bus}/api/agents/acp/{id_b}/transcript")).bearer_auth(&token);
        async move {
            let read: Value = request.send().await.expect("read_session").json().await.expect("json");
            read["queuedMessages"]
                .as_array()
                .expect("queuedMessages")
                .iter()
                .map(|queued| queued["qid"].as_str().expect("qid").to_string())
                .collect::<Vec<_>>()
        }
    };

    post("/api/agents/status/subscribe", json!({"target": target, "events": ["turn_end", "error"]})).await;
    let (status, body) = server
        .json("POST", &format!("/api/sessions/acp/{id_b}/message"), &json!({"text": "wait for me"}))
        .await;
    assert_eq!(status, 200, "{body}");
    wait_for(&server, &id_b, "beta's long turn to stream", |detail| {
        texts(detail).last().is_some_and(|last| last.2 == "Working on it")
    })
    .await;

    let first = post("/api/agents/send", json!({"target": target, "message": "first queued"})).await;
    let second = post("/api/agents/send", json!({"target": target, "message": "second queued", "queuePosition": "tail"})).await;
    assert_eq!((first["deliveryStatus"].as_str(), first["queuePosition"].as_u64()), (Some("queued"), Some(1)));
    assert_eq!(first["queueEnd"], "tail", "the tail by default: {first:#}");
    assert_eq!(second["queuePosition"], 2, "{second:#}");

    let jumped = post("/api/agents/send", json!({"target": target, "message": "jumped", "queuePosition": "head"})).await;
    assert_eq!((jumped["queuePosition"].as_u64(), jumped["queueEnd"].as_str()), (Some(1), Some("head")), "{jumped:#}");
    assert!(jumped.get("interrupted").is_none(), "nothing stopped: {jumped:#}");
    let qid = |sent: &Value| sent["qid"].as_str().expect("qid").to_string();
    assert_eq!(queue().await, [qid(&jumped), qid(&first), qid(&second)]);
    post("/api/agents/queue/cancel", json!({"target": target, "qid": qid(&jumped)})).await;
    assert_eq!(queue().await, [qid(&first), qid(&second)], "a message at the head is withdrawn like any other");

    let urgent = post(
        "/api/agents/send",
        json!({"target": target, "message": "urgent replacement", "delivery": "interrupt", "queuePosition": "head", "reason": "superseded"}),
    )
    .await;
    assert_eq!(urgent["deliveryStatus"], "queued", "{urgent:#}");
    assert_eq!((urgent["queuePosition"].as_u64(), urgent["queueEnd"].as_str()), (Some(1), Some("head")), "{urgent:#}");
    assert_eq!(urgent["interrupted"], true, "{urgent:#}");

    common::wait_for("beta to run every message", Duration::from_secs(20), || prompted(&work_b).len() == 5).await;
    wait_for(&server, &id_b, "beta to go quiet", |detail| {
        finished(detail) && detail["summary"]["resident"]["queued"] == 0
    })
    .await;
    assert_eq!(
        prompted(&work_b),
        ["beta task", "wait for me", "urgent replacement", "first queued", "second queued"],
        "the withdrawn message never ran"
    );
    assert!(was_sent(&work_b, "session/cancel"), "the long turn was stopped");

    // The stop handed beta to the message waiting at its head: no receipt for
    // it, and none for a turn with a message queued behind it. Only the last.
    let raw = || {
        calls(&work_a)
            .into_iter()
            .filter(|call| call["method"] == "session/prompt")
            .filter_map(|call| call["params"]["prompt"][0]["text"].as_str().map(str::to_string))
            .filter(|text| text.starts_with("<cross-session-message from=\"droppen\""))
            .collect::<Vec<_>>()
    };
    common::wait_for("alpha to hear beta's last turn end", Duration::from_secs(20), || !raw().is_empty()).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let heard = raw();
    assert_eq!(heard.len(), 1, "{heard:#?}");
    assert!(heard[0].contains(&format!(" event=\"turn_end\" subject=\"acp/{id_b}\" ")), "{}", heard[0]);
    assert!(heard.iter().all(|text| !text.contains(" event=\"error\" ")), "no false error: {heard:#?}");
    server.stop().await;
}

/// Every start of the stand-in, from `$FAKE_AGENT_SPAWNS`: its arguments and
/// where it ran.
fn spawns(log: &Path) -> Vec<(Vec<String>, String)> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(|line| {
            let spawn: Value = serde_json::from_str(line).expect("spawn");
            let argv = spawn["argv"].as_array().expect("argv").iter().map(|arg| arg.as_str().expect("arg").to_string()).collect();
            (argv, spawn["cwd"].as_str().expect("cwd").to_string())
        })
        .collect()
}

/// The starts of the stand-in that ran in `workdir`, by whether each had Turbo's flag.
fn flagged_in(log: &Path, workdir: &Path) -> Vec<bool> {
    let name = workdir.file_name().expect("a name").to_string_lossy().into_owned();
    spawns(log)
        .into_iter()
        .filter(|(_, cwd)| cwd.ends_with(&name))
        .map(|(argv, _)| argv.iter().any(|arg| arg == "--dangerously-skip-permissions"))
        .collect()
}

/// The modes the stand-in in `workdir` was switched to, in order.
fn modes_set(workdir: &Path) -> Vec<String> {
    calls(workdir)
        .iter()
        .filter(|call| call["method"] == "session/set_config_option" && call["params"]["configId"] == "mode")
        .map(|call| call["params"]["value"].as_str().expect("a mode").to_string())
        .collect()
}

/// The stand-in installed as a program called `agy`: Turbo's flag is known for
/// the agent `agy` running `agy`, and no other.
fn install_fake_agy(home: &Path) -> PathBuf {
    let bin = home.join("agy-bin");
    std::fs::create_dir_all(&bin).expect("bin dir");
    let path = bin.join("agy");
    std::fs::write(&path, FAKE_AGENT).expect("fake agent");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    path
}

/// The stand-in configured as `agy`, writing every start to `log`, with
/// `more` variables.
async fn configure_agy(server: &TestServer, program: &Path, log: &Path, more: &str) {
    configure_env(server, "agy", program, &format!("FAKE_AGENT_SPAWNS={}\n{more}", log.display())).await;
}

fn turbo_mode() -> Value {
    json!({
        "id": "turbo",
        "label": "Turbo",
        "description": "Restarts this session's agent with its skip-all-permissions flag and its most permissive mode: every tool call, terminal commands included, goes ahead unasked. Switching it on or off restarts the agent, which stops its background tasks",
        "dangerous": true,
    })
}

/// The session's live Turbo, as its process runs it.
fn live(detail: &Value) -> &Value {
    &detail["summary"]["resident"]["turbo"]
}

/// Start a session on `agent` in `workdir` with the permission `permission`.
async fn start_in(server: &TestServer, agent: &str, workdir: &Path, text: &str, permission: &str) -> String {
    let (status, body) = server
        .json(
            "POST",
            "/api/sessions/new",
            &json!({"source": "acp", "acpAgent": agent, "cwd": workdir, "text": text, "permission": permission}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    serde_json::from_str::<Value>(&body).expect("json")["id"].as_str().expect("id").to_string()
}

/// Pick `permission` for the session `id`, as the composer does.
async fn pick(server: &TestServer, id: &str, permission: &str) {
    let (status, body) = server
        .json("PUT", &format!("/api/composer-prefs/acp/{id}"), &json!({"permission": permission}))
        .await;
    assert_eq!(status, 200, "{body}");
}

/// Turbo is offered only where the agent's skip-all flag is known — the agent
/// `agy` running the program `agy` — and refused for any other agent; the probe
/// that reads an agent's modes never runs with the flag.
#[tokio::test]
async fn turbo_is_offered_only_to_agy_running_agy() {
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake(home.path());
    let agy = install_fake_agy(home.path());
    let log = home.path().join("spawns.jsonl");
    let workdir = workdirs(home.path(), &["work-other"]).remove(0);
    let server = TestServer::start_at(home.path(), None).await;
    configure(&server, &program).await;
    configure_agy(&server, &agy, &log, "").await;

    let other = server.get_json("/api/models?source=acp&acpAgent=fake").await;
    assert!(other["permissions"].as_array().expect("modes").iter().all(|mode| mode["id"] != "turbo"), "{other:#}");
    let listed = server.get_json("/api/models?source=acp&acpAgent=agy").await;
    assert_eq!(listed["permissions"].as_array().and_then(|list| list.last()), Some(&turbo_mode()), "{listed:#}");
    assert_eq!(listed["defaultPermission"], "default", "never Turbo: {listed:#}");
    assert!(spawns(&log).iter().all(|(argv, _)| argv == &["--acp", "--stdio"]), "the probe runs as configured: {:?}", spawns(&log));

    let (status, body) = server
        .json(
            "POST",
            "/api/sessions/new",
            &json!({"source": "acp", "acpAgent": "fake", "cwd": workdir, "text": "hi", "permission": "turbo"}),
        )
        .await;
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("has no Turbo"), "{body}");
    assert!(calls(&workdir).is_empty(), "nothing was started");

    // The agent `agy` pointed at another program: no flag known for it.
    configure_agy(&server, &program, &log, "").await;
    let pointed = server.get_json("/api/models?source=acp&acpAgent=agy").await;
    assert!(pointed["permissions"].as_array().expect("modes").iter().all(|mode| mode["id"] != "turbo"), "{pointed:#}");
    server.stop().await;
}

/// A start in Turbo — as `POST /api/sessions/new` with it, or any explicit
/// start — runs this session's process with the flag from its first spawn and
/// sets the agent to `auto`; no other session's process has it. Leaving Turbo
/// restarts without the flag, reopens the session and sets the picked mode
/// back; a message in Turbo restarts with the flag and sets `auto` again. The
/// transcript says each time, and the session's live state says it throughout.
#[tokio::test]
async fn turbo_runs_this_sessions_process_with_the_flag_and_auto_and_a_switch_restarts_and_reloads_it() {
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake_agy(home.path());
    let log = home.path().join("spawns.jsonl");
    let dirs = workdirs(home.path(), &["work-turbo", "work-plain"]);
    let server = TestServer::start_at(home.path(), None).await;
    configure_agy(&server, &program, &log, "").await;

    let id = start_in(&server, "agy", &dirs[0], "hi", "turbo").await;
    let detail = wait_for(&server, &id, "the Turbo turn", finished).await;
    assert_eq!(detail["injection"]["state"], "ok", "{detail:#}");
    assert_eq!(detail["cliChoice"]["permission"], "turbo", "{detail:#}");
    assert_eq!(live(&detail), &json!({"on": true, "wanted": true, "unavailable": false, "mode": "auto"}), "{detail:#}");
    assert_eq!(flagged_in(&log, &dirs[0]), [true]);
    assert_eq!(modes_set(&dirs[0]), ["auto"], "the flag and the mode");
    assert!(
        texts(&detail).contains(&item("system", "text", "Turbo on: this session's agent runs with --dangerously-skip-permissions + mode auto")),
        "{:#?}",
        texts(&detail)
    );

    // Another session of the same agent runs as configured.
    let other = start(&server, "agy", &dirs[1], "hi").await;
    let plain = wait_for(&server, &other, "the plain turn", finished).await;
    assert_eq!(flagged_in(&log, &dirs[1]), [false]);
    assert_eq!(live(&plain)["on"], false, "{plain:#}");

    // A pick out of Turbo, between turns: restarted without the flag,
    // reopened, and the picked mode set back.
    pick(&server, &id, "accept-edits").await;
    let detail = wait_for(&server, &id, "the session out of Turbo", |d| d["cliChoice"]["permission"] == "accept-edits").await;
    assert_eq!(live(&detail), &json!({"on": false, "wanted": false, "unavailable": false, "mode": "accept-edits"}), "{detail:#}");
    assert_eq!(flagged_in(&log, &dirs[0]), [true, false]);
    assert_eq!(modes_set(&dirs[0]), ["auto", "accept-edits"]);
    assert!(calls(&dirs[0]).iter().any(|call| call["method"] == "session/load"), "reopened in the new process");
    assert!(
        texts(&detail).contains(&item("system", "text", "Turbo off: this session's agent runs without --dangerously-skip-permissions")),
        "{:#?}",
        texts(&detail)
    );

    // A message in Turbo: restarted with the flag and `auto` before its turn.
    let (status, body) = server
        .json("POST", &format!("/api/sessions/acp/{id}/message"), &json!({"text": "again", "permission": "turbo"}))
        .await;
    assert_eq!(status, 200, "{body}");
    let detail = wait_for(&server, &id, "the second Turbo turn", |d| finished(d) && d["cliChoice"]["permission"] == "turbo").await;
    assert_eq!(detail["injection"]["state"], "ok", "{detail:#}");
    assert_eq!(live(&detail)["on"], true, "{detail:#}");
    assert_eq!(flagged_in(&log, &dirs[0]), [true, false, true]);
    assert_eq!(calls(&dirs[0]).iter().filter(|call| call["method"] == "session/load").count(), 2);
    assert_eq!(modes_set(&dirs[0]), ["auto", "accept-edits", "auto"], "set again after the reload");
    server.stop().await;
}

/// A session in Turbo says so however far back its last `config` record is:
/// the process still runs with the flag, its live state says so, and so does
/// its transcript, read back as far as that record.
#[tokio::test]
async fn a_long_turbo_session_still_says_turbo_when_its_config_record_is_far_back() {
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake_agy(home.path());
    let log = home.path().join("spawns.jsonl");
    let workdir = workdirs(home.path(), &["work-long"]).remove(0);
    let server = TestServer::start_at(home.path(), None).await;
    configure_agy(&server, &program, &log, "").await;

    let id = start_in(&server, "agy", &workdir, "hi", "turbo").await;
    wait_for(&server, &id, "the Turbo turn", finished).await;
    let long = "x".repeat(90_000);
    let (status, body) = server
        .json("POST", &format!("/api/sessions/acp/{id}/message"), &json!({"text": long, "permission": "turbo"}))
        .await;
    assert_eq!(status, 200, "{body}");
    let detail = wait_for(&server, &id, "the long turn", |d| finished(d) && texts(d).len() >= 10).await;
    assert_eq!(detail["cliChoice"]["permission"], "turbo", "the transcript still says so: {:#}", detail["cliChoice"]);
    assert_eq!(live(&detail)["on"], true, "{detail:#}");
    assert_eq!(flagged_in(&log, &workdir), [true]);
    server.stop().await;
}

/// A switch never cuts a turn short: the process restarts once the turn in
/// flight ends.
#[tokio::test]
async fn a_switch_out_of_turbo_waits_for_the_turn_in_flight() {
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake_agy(home.path());
    let log = home.path().join("spawns.jsonl");
    let workdir = workdirs(home.path(), &["work-busy"]).remove(0);
    let server = TestServer::start_at(home.path(), None).await;
    configure_agy(&server, &program, &log, "").await;

    let id = start_in(&server, "agy", &workdir, "wait", "turbo").await;
    wait_for(&server, &id, "the Turbo turn running", |d| d["injection"]["state"] == "running").await;

    pick(&server, &id, "default").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(flagged_in(&log, &workdir), [true], "not while the turn runs");
    let detail = server.get_json(&format!("/api/sessions/acp/{id}")).await;
    assert_eq!(detail["injection"]["state"], "running", "{detail:#}");
    assert_eq!(live(&detail), &json!({"on": true, "wanted": false, "unavailable": false, "mode": "auto"}), "the switch waits: {detail:#}");

    let (status, body) = server.json("POST", &format!("/api/sessions/acp/{id}/interrupt"), &json!({})).await;
    assert_eq!(status, 200, "{body}");
    wait_for(&server, &id, "the session out of Turbo", |d| d["cliChoice"]["permission"] == "default").await;
    assert_eq!(flagged_in(&log, &workdir), [true, false]);
    server.stop().await;
}

/// The marks of the stand-in's starts that ran in `workdir`, in order.
fn marks_in(log: &Path, workdir: &Path) -> Vec<Option<String>> {
    let name = workdir.file_name().expect("a name").to_string_lossy().into_owned();
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("spawn"))
        .filter(|spawn| spawn["cwd"].as_str().is_some_and(|cwd| cwd.ends_with(&name)))
        .map(|spawn| spawn["mark"].as_str().map(str::to_owned))
        .collect()
}

/// A process on its way out for a changed configuration does not keep the
/// flag for what is queued once Turbo is left: it is restarted as configured
/// now, without the flag, before the next turn.
#[tokio::test]
async fn leaving_turbo_on_a_retiring_process_restarts_it_before_the_queued_turn() {
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake_agy(home.path());
    let log = home.path().join("spawns.jsonl");
    let workdir = workdirs(home.path(), &["work-retiring"]).remove(0);
    let server = TestServer::start_at(home.path(), None).await;
    configure_agy(&server, &program, &log, "FAKE_AGENT_MARK=one").await;

    let id = start_in(&server, "agy", &workdir, "wait", "turbo").await;
    wait_for(&server, &id, "the Turbo turn running", |d| d["injection"]["state"] == "running").await;
    let (status, body) = server
        .json("POST", &format!("/api/sessions/acp/{id}/message"), &json!({"text": "queued", "permission": "turbo"}))
        .await;
    assert_eq!(status, 200, "{body}");
    // The agent is configured anew while its turn runs: the process retires.
    configure_agy(&server, &program, &log, "FAKE_AGENT_MARK=two").await;
    pick(&server, &id, "default").await;

    let (status, body) = server.json("POST", &format!("/api/sessions/acp/{id}/interrupt"), &json!({})).await;
    assert_eq!(status, 200, "{body}");
    let detail = wait_for(&server, &id, "the queued turn", |d| finished(d) && texts(d).iter().any(|(_, _, text)| text == "queued")).await;
    assert_eq!(detail["injection"]["state"], "ok", "{detail:#}");
    assert_eq!(flagged_in(&log, &workdir), [true, false], "restarted without the flag before the turn");
    assert_eq!(marks_in(&log, &workdir), [Some("one".to_string()), Some("two".to_string())], "as configured now");
    assert_ne!(detail["cliChoice"]["permission"], "turbo", "{detail:#}");
    let methods: Vec<String> = calls(&workdir).iter().map(|call| call["method"].as_str().unwrap_or_default().to_string()).collect();
    let last_load = methods.iter().rposition(|method| method == "session/load").expect("reloaded");
    let last_prompt = methods.iter().rposition(|method| method == "session/prompt").expect("prompted");
    assert!(last_load < last_prompt, "the queued turn ran in the restarted process: {methods:?}");
    server.stop().await;
}

/// A pick that comes while the process is restarting is taken before the next
/// turn: the message queued meanwhile runs without the flag.
#[tokio::test]
async fn a_pick_during_a_turbo_restart_is_taken_before_the_next_turn() {
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake_agy(home.path());
    let log = home.path().join("spawns.jsonl");
    let workdir = workdirs(home.path(), &["work-restart"]).remove(0);
    let server = TestServer::start_at(home.path(), None).await;
    configure_agy(&server, &program, &log, "FAKE_AGENT_SLOW_WITH_FLAG=1.5").await;

    let id = start(&server, "agy", &workdir, "hi").await;
    wait_for(&server, &id, "the plain turn", finished).await;
    pick(&server, &id, "turbo").await;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while flagged_in(&log, &workdir) != [false, true] {
        assert!(std::time::Instant::now() < deadline, "the flagged restart: {:?}", spawns(&log));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Mid-restart: a message in `auto` goes into the queue.
    let (status, body) = server
        .json("POST", &format!("/api/sessions/acp/{id}/message"), &json!({"text": "queued", "permission": "auto"}))
        .await;
    assert_eq!(status, 200, "{body}");
    let detail = wait_for(&server, &id, "the queued turn", |d| finished(d) && texts(d).iter().any(|(_, _, text)| text == "queued")).await;
    assert_eq!(detail["injection"]["state"], "ok", "{detail:#}");
    assert_eq!(flagged_in(&log, &workdir), [false, true, false], "out of Turbo before the turn");
    assert_eq!(detail["cliChoice"]["permission"], "auto", "{detail:#}");
    let methods: Vec<String> = calls(&workdir).iter().map(|call| call["method"].as_str().unwrap_or_default().to_string()).collect();
    let last_load = methods.iter().rposition(|method| method == "session/load").expect("reloaded");
    let last_prompt = methods.iter().rposition(|method| method == "session/prompt").expect("prompted");
    assert!(last_load < last_prompt, "the turn ran in the process restarted without the flag: {methods:?}");
    server.stop().await;
}

/// A process that will not start with the flag is started without it — at a
/// session's start and at a switch — and the session is told, its stored pick
/// goes back to the mode it runs in, and a later message's stale pick of Turbo
/// does not try again; only a pick of Turbo does.
#[tokio::test]
async fn an_agent_that_will_not_start_with_the_flag_runs_without_it_and_says_so() {
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake_agy(home.path());
    let log = home.path().join("spawns.jsonl");
    let dirs = workdirs(home.path(), &["work-refuses", "work-switch"]);
    let server = TestServer::start_at(home.path(), None).await;
    configure_agy(&server, &program, &log, "FAKE_AGENT_FAIL_WITH_FLAG=1").await;

    let id = start_in(&server, "agy", &dirs[0], "hi", "turbo").await;
    let detail = wait_for(&server, &id, "the turn without Turbo", finished).await;
    assert_eq!(detail["injection"]["state"], "ok", "{detail:#}");
    assert_ne!(detail["cliChoice"]["permission"], "turbo", "{detail:#}");
    assert_eq!(live(&detail), &json!({"on": false, "wanted": false, "unavailable": true, "mode": "default"}), "{detail:#}");
    assert_eq!(flagged_in(&log, &dirs[0]), [true, false]);
    let said = texts(&detail);
    assert!(said.iter().any(|(role, _, text)| role == "system" && text.starts_with("Turbo could not start")), "{said:#?}");
    assert!(said.contains(&item("system", "text", "Turbo off: this session's agent runs without --dangerously-skip-permissions")), "{said:#?}");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let prefs = server.get_json("/api/composer-prefs").await;
        if prefs["sessions"][format!("acp/{id}")]["permission"] == "default" {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "the stored pick put back: {prefs:#}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    // A stale message in Turbo does not try the flag again.
    let (status, body) = server
        .json("POST", &format!("/api/sessions/acp/{id}/message"), &json!({"text": "stale", "permission": "turbo"}))
        .await;
    assert_eq!(status, 200, "{body}");
    wait_for(&server, &id, "the stale turn", |d| finished(d) && texts(d).iter().any(|(_, _, text)| text == "stale")).await;
    assert_eq!(flagged_in(&log, &dirs[0]), [true, false], "no retry");

    // A pick of Turbo does — and falls back again, between turns.
    pick(&server, &id, "turbo").await;
    let detail = wait_for(&server, &id, "the second failed try", |d| live(d)["unavailable"] == true && flagged_in(&log, &dirs[0]).len() == 4).await;
    assert_eq!(flagged_in(&log, &dirs[0]), [true, false, true, false]);
    assert_ne!(detail["cliChoice"]["permission"], "turbo", "{detail:#}");
    server.stop().await;
}

/// Turbo's mode that will not set leaves the session in Turbo — the flag is
/// what Turbo is — and says so, in the transcript and the live state.
#[tokio::test]
async fn a_mode_that_will_not_set_leaves_turbo_on_and_says_so() {
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake_agy(home.path());
    let log = home.path().join("spawns.jsonl");
    let workdir = workdirs(home.path(), &["work-mode"]).remove(0);
    let server = TestServer::start_at(home.path(), None).await;
    configure_agy(&server, &program, &log, "FAKE_AGENT_REFUSE=mode=auto").await;

    let id = start_in(&server, "agy", &workdir, "hi", "turbo").await;
    let detail = wait_for(&server, &id, "the Turbo turn", finished).await;
    assert_eq!(detail["injection"]["state"], "ok", "the turn runs: {detail:#}");
    assert_eq!(detail["cliChoice"]["permission"], "turbo", "{detail:#}");
    assert_eq!(live(&detail), &json!({"on": true, "wanted": true, "unavailable": false, "mode": "default"}), "{detail:#}");
    assert_eq!(flagged_in(&log, &workdir), [true]);
    let said = texts(&detail);
    assert!(
        said.iter().any(|(role, _, text)| role == "system" && text.starts_with("Turbo is on, but the agent's mode could not be set to auto")),
        "{said:#?}"
    );
    server.stop().await;
}

/// Call `POST /api/agents/sessions` over the agent bus as the ACP session `caller_id`.
async fn post_as_acp_agent(server: &TestServer, caller_id: &str, path: &str, body: &Value) -> (u16, Value) {
    let secret = droppen_notify::notify::store::secret(&server.paths)
        .await
        .expect("agent bus secret");
    let source = droppen_sessions::Source::parse("acp").expect("acp source");
    let token = droppen_drive::agents::mint_token_with_secret(&secret, server.paths.instance(), source, caller_id);
    let bearer = format!("Bearer {token}");
    let encoded = serde_json::to_vec(body).expect("encode body");
    let (status, raw) = server
        .request("POST", path, &[("Content-Type", "application/json"), ("Authorization", &bearer)], &encoded)
        .await;
    let parsed = serde_json::from_str(&raw).unwrap_or_else(|_| Value::String(raw));
    (status, parsed)
}

/// `start_session(source: "acp", acpAgent: "agy", permission: "turbo")` over the
/// agent bus (`POST /api/agents/sessions`) spawns `agy` with
/// `--dangerously-skip-permissions`, sets its ACP mode to `auto`, records
/// `turbo` only on the spawned session (never as a default), leaves a following
/// default `start_session` in safe `auto` without the flag, and rejects `turbo`
/// with 409 for any non-`agy` ACP agent.
#[tokio::test]
async fn agent_start_session_turbo_runs_agy_with_flag_and_auto_and_refuses_other_acp_agents() {
    let home = tempfile::tempdir().expect("tempdir");
    let fake_program = install_fake(home.path());
    let agy_program = install_fake_agy(home.path());
    let log = home.path().join("spawns.jsonl");
    let dirs = workdirs(home.path(), &["work-caller", "work-turbo", "work-default", "work-other"]);
    let server = TestServer::start_at(home.path(), None).await;
    configure(&server, &fake_program).await;
    configure_agy(&server, &agy_program, &log, "").await;

    // Seed an owned caller session so the agent bus token authenticates as a real session.
    let caller_id = start(&server, "fake", &dirs[0], "caller ready").await;
    wait_for(&server, &caller_id, "caller turn", finished).await;

    // 1. Explicit `permission: "turbo"` on `agy` spawns with the skip-all flag and sets mode `auto`.
    let (status, started) = post_as_acp_agent(
        &server,
        &caller_id,
        "/api/agents/sessions",
        &json!({
            "source": "acp",
            "acpAgent": "agy",
            "cwd": dirs[1],
            "initialPrompt": "run in turbo",
            "permission": "turbo",
            "statusReceipts": false,
        }),
    )
    .await;
    assert_eq!(status, 200, "{started:#}");
    assert_eq!(started["permission"], "turbo", "{started:#}");
    assert_eq!(started["permissionSource"], "explicit", "{started:#}");
    let turbo_id = started["id"].as_str().expect("spawned session id").to_string();

    let detail = wait_for(&server, &turbo_id, "the agent-started Turbo turn", finished).await;
    assert_eq!(detail["injection"]["state"], "ok", "{detail:#}");
    assert_eq!(detail["cliChoice"]["permission"], "turbo", "{detail:#}");
    assert_eq!(
        live(&detail),
        &json!({"on": true, "wanted": true, "unavailable": false, "mode": "auto"}),
        "{detail:#}"
    );
    assert_eq!(flagged_in(&log, &dirs[1]), [true], "spawn must carry --dangerously-skip-permissions");
    assert_eq!(modes_set(&dirs[1]), ["auto"], "fake agy must receive mode auto");
    assert!(
        texts(&detail).contains(&item(
            "system",
            "text",
            "Turbo on: this session's agent runs with --dangerously-skip-permissions + mode auto"
        )),
        "{:#?}",
        texts(&detail)
    );

    // Turbo stays scoped to this session and is never written into `composer_prefs.defaults`.
    let prefs = server.get_json("/api/composer-prefs").await;
    assert_eq!(prefs["sessions"][format!("acp/{turbo_id}")]["permission"], "turbo", "{prefs:#}");
    assert!(
        prefs["defaults"]["acp"]["permission"].is_null(),
        "turbo must never be saved as the ACP default: {prefs:#}"
    );

    // 2. Omitting `permission` on a subsequent `start_session` for `agy` picks safe `auto` without the flag.
    let (status, default_started) = post_as_acp_agent(
        &server,
        &caller_id,
        "/api/agents/sessions",
        &json!({
            "source": "acp",
            "acpAgent": "agy",
            "cwd": dirs[2],
            "initialPrompt": "run in default auto",
            "statusReceipts": false,
        }),
    )
    .await;
    assert_eq!(status, 200, "{default_started:#}");
    assert_eq!(default_started["permission"], "auto", "{default_started:#}");
    assert_eq!(default_started["permissionSource"], "default", "{default_started:#}");
    let default_id = default_started["id"].as_str().expect("default session id").to_string();

    let plain = wait_for(&server, &default_id, "the agent-started default turn", finished).await;
    assert_eq!(plain["injection"]["state"], "ok", "{plain:#}");
    assert_eq!(flagged_in(&log, &dirs[2]), [false], "default start_session must not carry the skip-all flag");
    assert_eq!(modes_set(&dirs[2]), ["auto"], "default start_session sets mode auto");
    assert_eq!(live(&plain)["on"], false, "{plain:#}");

    // 3. Requesting `permission: "turbo"` for a non-`agy` ACP agent is rejected with 409 Conflict.
    let (status, refused) = post_as_acp_agent(
        &server,
        &caller_id,
        "/api/agents/sessions",
        &json!({
            "source": "acp",
            "acpAgent": "fake",
            "cwd": dirs[3],
            "initialPrompt": "should be refused",
            "permission": "turbo",
            "statusReceipts": false,
        }),
    )
    .await;
    assert_eq!(status, 409, "{refused:#}");
    assert!(
        refused.to_string().contains("has no Turbo"),
        "expected refusal explaining Turbo is unsupported: {refused:#}"
    );
    assert!(calls(&dirs[3]).is_empty(), "non-agy agent must not be spawned");

    server.stop().await;
}

/// What a start or a message may pick is what the agent offers. A model or
/// an effort it does not is refused on New Session's route and on
/// `start_session` alike, before anything of the session runs — even when
/// nothing asked the agent for its list yet — naming what it does offer.
/// `start_session` answers with the model and effort the session runs on —
/// picked, the agent's own, or the rung the agent moved to itself on a
/// switch — which is what its transcript then says. A
/// message to the session, running or reopened after a restart, is held to
/// the same.
#[tokio::test]
async fn a_start_or_a_message_takes_only_what_the_agent_offers_and_says_what_it_runs_on() {
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake(home.path());
    let dirs = workdirs(home.path(), &["work-caller", "work-refused", "work-picked", "work-default", "work-moved"]);
    let server = TestServer::start_at(home.path(), None).await;
    // Its own ladder for `big`, none for `fixed`, published up front.
    configure_env(
        &server,
        "fake",
        &program,
        "FAKE_AGENT_EFFORTS=openrouter:vendor/big=low/high,fake:fixed=\nFAKE_AGENT_VARIANTS=1\nFAKE_AGENT_LAST_MODEL=fake:fixed",
    )
    .await;
    let error = |body: &str| serde_json::from_str::<Value>(body).expect("a JSON refusal")["error"].as_str().unwrap_or_default().to_string();
    let no_model = r#"fake has no model "fake:nope"; it offers "fake:small", "openrouter:vendor/big", "fake:fixed""#;
    let no_auto_on_big = r#"fake has no effort "auto" for "openrouter:vendor/big"; it offers "low", "high""#;
    let no_effort_on_fixed = r#"fake has no effort "high" for "fake:fixed": that model takes no effort"#;

    // 1. New Session's route, with nothing asked of the agent before.
    for (model, effort, said) in [
        ("fake:nope", None, no_model),
        ("openrouter:vendor/big", Some("auto"), no_auto_on_big),
        ("fake:fixed", Some("high"), no_effort_on_fixed),
    ] {
        let mut body = json!({"source": "acp", "acpAgent": "fake", "cwd": dirs[1], "text": "hi", "model": model});
        if let Some(effort) = effort {
            body["effort"] = json!(effort);
        }
        let (status, refused) = server.json("POST", "/api/sessions/new", &body).await;
        assert_eq!(status, 409, "{model} {effort:?}: {refused}");
        assert_eq!(error(&refused), said);
    }
    assert!(calls(&dirs[1]).is_empty(), "nothing of a session ran");

    // 2. `start_session`, in the same words.
    let caller_id = start(&server, "fake", &dirs[0], "caller ready").await;
    wait_for(&server, &caller_id, "the caller's turn", finished).await;
    let start_session = |cwd: &PathBuf, picks: Value| {
        let mut body = json!({"source": "acp", "acpAgent": "fake", "cwd": cwd, "initialPrompt": "hi", "statusReceipts": false});
        body.as_object_mut().unwrap().extend(picks.as_object().unwrap().clone());
        body
    };
    for (picks, said) in [
        (json!({"model": "fake:nope"}), no_model),
        (json!({"model": "openrouter:vendor/big", "effort": "auto"}), no_auto_on_big),
        (json!({"model": "fake:fixed", "effort": "high"}), no_effort_on_fixed),
    ] {
        let (status, refused) = post_as_acp_agent(&server, &caller_id, "/api/agents/sessions", &start_session(&dirs[1], picks.clone())).await;
        assert_eq!(status, 409, "{picks}: {refused:#}");
        assert_eq!(refused["error"], said, "{picks}");
    }
    assert!(calls(&dirs[1]).is_empty(), "nothing of a session ran");

    // 3. Picked: the answer names what runs, and the transcript says the same.
    let (status, picked) = post_as_acp_agent(
        &server,
        &caller_id,
        "/api/agents/sessions",
        &start_session(&dirs[2], json!({"model": "openrouter:vendor/big", "effort": "high"})),
    )
    .await;
    assert_eq!(status, 200, "{picked:#}");
    assert_eq!((&picked["model"], &picked["effort"]), (&json!("openrouter:vendor/big"), &json!("high")), "{picked:#}");
    assert_eq!(picked["choiceConfirmed"], true, "as the session reported it: {picked:#}");
    let picked_id = picked["id"].as_str().expect("id").to_string();
    let detail = wait_for(&server, &picked_id, "the picked turn", finished).await;
    assert_eq!(detail["injection"]["state"], "ok", "{detail:#}");
    assert_eq!((&detail["cliChoice"]["model"], &detail["cliChoice"]["effort"]), (&picked["model"], &picked["effort"]));

    // 4. Nothing picked: the agent's own defaults, named.
    let (status, plain) = post_as_acp_agent(&server, &caller_id, "/api/agents/sessions", &start_session(&dirs[3], json!({}))).await;
    assert_eq!(status, 200, "{plain:#}");
    assert_eq!((&plain["model"], &plain["effort"]), (&json!("fake:small"), &json!("auto")), "{plain:#}");
    assert_eq!(plain["choiceConfirmed"], true, "{plain:#}");
    let plain_id = plain["id"].as_str().expect("id").to_string();
    let detail = wait_for(&server, &plain_id, "the default turn", finished).await;
    assert_eq!((&detail["cliChoice"]["model"], &detail["cliChoice"]["effort"]), (&plain["model"], &plain["effort"]));

    // A switch with no effort picked, to a model without the rung the session
    // stands on: the agent moves to one of its own, and the answer names it.
    let (status, moved) =
        post_as_acp_agent(&server, &caller_id, "/api/agents/sessions", &start_session(&dirs[4], json!({"model": "openrouter:vendor/big"}))).await;
    assert_eq!(status, 200, "{moved:#}");
    assert_eq!((&moved["model"], &moved["effort"]), (&json!("openrouter:vendor/big"), &json!("low")), "{moved:#}");
    assert_eq!(moved["choiceConfirmed"], true, "{moved:#}");
    let moved_id = moved["id"].as_str().expect("id").to_string();
    let detail = wait_for(&server, &moved_id, "the moved turn", finished).await;
    assert_eq!((&detail["cliChoice"]["model"], &detail["cliChoice"]["effort"]), (&moved["model"], &moved["effort"]));

    // 5. A message to the running session: its own ladder, and the switch's.
    let send = |picks: Value| {
        let mut body = json!({"text": "again"});
        body.as_object_mut().unwrap().extend(picks.as_object().unwrap().clone());
        body
    };
    let message_path = format!("/api/sessions/acp/{picked_id}/message");
    for (picks, said) in [
        (json!({"model": "fake:nope"}), no_model),
        (json!({"effort": "auto"}), no_auto_on_big),
        (json!({"model": "fake:fixed", "effort": "high"}), no_effort_on_fixed),
    ] {
        let (status, refused) = server.json("POST", &message_path, &send(picks.clone())).await;
        assert_eq!(status, 409, "{picks}: {refused}");
        assert_eq!(error(&refused), said, "{picks}");
    }
    // The session runs `big`, whose rungs are its options now; `small` is held
    // to its own, which `big`'s do not include.
    let (status, body) = server.json("POST", &message_path, &send(json!({"model": "fake:small", "effort": "auto"}))).await;
    assert_eq!(status, 200, "{body}");
    let detail = wait_for(&server, &picked_id, "the switch back", |detail| finished(detail) && detail["cliChoice"]["model"] == "fake:small").await;
    assert_eq!((&detail["injection"]["state"], &detail["cliChoice"]["effort"]), (&json!("ok"), &json!("auto")), "{detail:#}");
    let sent = calls(&dirs[2]).len();

    // 6. Reopened after a restart, with nothing asked of the agent since.
    server.stop().await;
    let server = TestServer::start_at(home.path(), None).await;
    for (picks, said) in [(json!({"model": "fake:nope"}), no_model), (json!({"model": "fake:fixed", "effort": "high"}), no_effort_on_fixed)] {
        let (status, refused) = server.json("POST", &message_path, &send(picks.clone())).await;
        assert_eq!(status, 409, "{picks}: {refused}");
        assert_eq!(error(&refused), said, "{picks}");
    }
    assert_eq!(calls(&dirs[2]).len(), sent, "the session's agent was not started for them");
    let (status, body) = server.json("POST", &message_path, &send(json!({"model": "openrouter:vendor/big", "effort": "low"}))).await;
    assert_eq!(status, 200, "{body}");
    let detail = wait_for(&server, &picked_id, "the reopened turn", |detail| finished(detail) && detail["cliChoice"]["effort"] == "low").await;
    assert_eq!(detail["injection"]["state"], "ok", "{detail:#}");
    assert_eq!(detail["cliChoice"]["model"], "openrouter:vendor/big");
    server.stop().await;
}

/// A `start_session` given up on while it waits for the session's first
/// message to set its model and effort leaves the session fully on record:
/// its lineage — which status receipts and the spawn limits read — is written
/// before that wait, so only the answer is lost.
#[tokio::test]
async fn a_start_session_given_up_on_while_it_waits_leaves_the_session_on_record() {
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake(home.path());
    let dirs = workdirs(home.path(), &["work-caller", "work-slow"]);
    let server = TestServer::start_at(home.path(), None).await;
    configure(&server, &program).await;
    // Every switch takes longer than a start waits for one, and the caller
    // longer still.
    configure_env(&server, "slow", &program, "FAKE_AGENT_SLOW=session/set_config_option=8").await;
    let caller_id = start(&server, "fake", &dirs[0], "caller ready").await;
    wait_for(&server, &caller_id, "the caller's turn", finished).await;

    let secret = droppen_notify::notify::store::secret(&server.paths).await.expect("agent bus secret");
    let source = droppen_sessions::Source::parse("acp").expect("acp source");
    let token = droppen_drive::agents::mint_token_with_secret(&secret, server.paths.instance(), source, &caller_id);
    let http = reqwest::Client::builder().no_proxy().build().expect("a client");
    let given_up = http
        .post(format!("http://{}/api/agents/sessions", server.addr))
        .bearer_auth(&token)
        .timeout(Duration::from_secs(3))
        .json(&json!({
            "source": "acp",
            "acpAgent": "slow",
            "cwd": dirs[1],
            "initialPrompt": "hi",
            "model": "openrouter:vendor/big",
            "statusReceipts": false,
        }))
        .send()
        .await;
    assert!(given_up.as_ref().is_err_and(reqwest::Error::is_timeout), "given up on while it waits: {given_up:?}");

    let listed: Value = http
        .get(format!("http://{}/api/agents?createdBy=self", server.addr))
        .bearer_auth(&token)
        .send()
        .await
        .expect("list")
        .json()
        .await
        .expect("json");
    // The caller started nothing else.
    let spawned = listed["agents"].as_array().expect("agents");
    assert_eq!(spawned.len(), 1, "{listed:#}");
    assert_eq!(spawned[0]["createdBy"], format!("acp/{caller_id}"), "{listed:#}");
    assert_eq!(spawned[0]["reportTo"], format!("acp/{caller_id}"), "{listed:#}");
    server.stop().await;
}
