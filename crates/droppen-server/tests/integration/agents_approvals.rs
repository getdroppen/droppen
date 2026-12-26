//! `[agents] approvals = "off"` on a real server, for sessions that were there
//! before it: turning it off takes a restart, and the sessions, their tokens
//! and the prompts they wait on all outlive one.

use crate::support;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use droppen_instance::instance::DEFAULT_INSTANCE;
use serde_json::{json, Value};
use support::{common, Probe};

mod acp;

const BOSS: &str = "eeeeeeee-1111-4111-8111-eeeeeeeeeeee";

/// A `claude` that asks to run a tool when its message says "tool", asks a
/// question when it says "question", and ends the turn once it is answered.
/// The prompt is `req-<the name of its working directory>`, where everything it
/// reads goes to `stdin.jsonl`.
const ASKING_CLAUDE: &str = r#"#!/usr/bin/env python3
import json, os, sys

root = cwd = os.getcwd()
while root != "/" and not os.path.exists(os.path.join(root, ".rh-test-root")):
    root = os.path.dirname(root)
if root == "/":
    sys.exit(97)

def emit(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()

def ask(tool, given):
    emit({"type": "control_request", "request_id": "req-" + os.path.basename(cwd), "request": {
        "subtype": "can_use_tool", "tool_name": tool, "tool_use_id": "toolu_1", "input": given}})

args = sys.argv[1:]
session = next((args[at + 1] for at, arg in enumerate(args) if arg in ("--session-id", "--resume")), "")
emit({"type": "system", "subtype": "init", "session_id": session, "model": "claude-sonnet-4-6"})
for line in sys.stdin:
    with open(os.path.join(cwd, "stdin.jsonl"), "a", encoding="utf-8") as seen:
        seen.write(line)
    message = json.loads(line)
    if message.get("type") == "control_response":
        emit({"type": "result", "subtype": "success", "is_error": False, "result": "done"})
    elif message.get("type") == "control_request":
        emit({"type": "control_response", "response": {"subtype": "success", "request_id": message.get("request_id")}})
    elif "please ask a question" in line:
        ask("AskUserQuestion", {"questions": [{"question": "Go on?", "header": "Go", "multiSelect": False,
                                               "options": [{"label": "Yes", "description": "go"}, {"label": "No", "description": "stop"}]}]})
    elif "please run a tool" in line:
        ask("Bash", {"command": "cargo test"})
    else:
        emit({"type": "result", "subtype": "success", "is_error": False, "result": "ok"})
"#;

/// What the CLI in `dir` was answered.
fn answered(dir: &Path) -> Vec<Value> {
    let seen = std::fs::read_to_string(dir.join("stdin.jsonl")).unwrap_or_default();
    seen.lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|message| message["type"] == "control_response")
        .collect()
}

/// The home directory of a test, with the session `boss` of the CLI's own in
/// it: `boss`'s token, and where the CLI's transcripts are.
async fn home_of_boss(home: &Path) -> (String, PathBuf) {
    let probe = Probe::start_at(home).await;
    let root = probe.managed_root();
    let dir = home.join("boss");
    std::fs::create_dir_all(&dir).expect("a directory");
    probe.seed_session(&root, BOSS, &dir);
    let secret = probe.bus_secret().await;
    probe.stop().await;
    let token = droppen_drive::agents::mint_token_with_secret(&secret, DEFAULT_INSTANCE, droppen_sessions::Source::Claude, BOSS);
    (token, root)
}

struct Server {
    spawned: common::Spawned,
    token: String,
}

impl Server {
    async fn start(home: &Path, token: &str, env: &[(&str, &str)]) -> Self {
        Self {
            spawned: common::spawn_server(home, DEFAULT_INSTANCE, env).await,
            token: token.to_string(),
        }
    }

    async fn as_boss(&self, method: &str, path: &str, body: Option<&Value>) -> (u16, Value) {
        common::http_json(self.spawned.addr, method, path, Some(&self.token), body).await
    }

    async fn as_person(&self, path: &str, body: &Value) -> (u16, Value) {
        common::http_json(self.spawned.addr, "POST", path, None, Some(body)).await
    }

    /// Start a session of `boss` in `dir`.
    async fn start_in(&self, dir: &Path, prompt: &str, permission: Option<&str>) -> (u16, Value) {
        // Without receipts: one would start a turn of `boss`.
        let mut body = json!({"cwd": dir.to_string_lossy(), "initialPrompt": prompt, "statusReceipts": false});
        if let Some(permission) = permission {
            body["permission"] = json!(permission);
        }
        self.as_boss("POST", "/api/agents/sessions", Some(&body)).await
    }

    /// The prompts that wait, once there are `count` of them and each can be
    /// answered: the session's process has to be there for that.
    async fn pending(&self, count: u64) -> Value {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let (status, listed) = self.as_boss("GET", "/api/agents/pending", None).await;
            assert_eq!(status, 200, "{listed}");
            if listed["total"].as_u64() == Some(count) {
                return listed;
            }
            assert!(std::time::Instant::now() < deadline, "{count} prompts never came: {listed}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn answer_tool(&self, session: &str, prompt: &str, decision: &str) -> (u16, Value) {
        let body = json!({"target": session, "requestId": prompt, "decision": decision, "reason": "it is a test"});
        self.as_boss("POST", "/api/agents/permissions/answer", Some(&body)).await
    }

    async fn answer_question(&self, session: &str) -> (u16, Value) {
        let body = json!({"target": session, "requestId": "req-question", "answers": {"Go on?": "Yes"}, "reason": "it is a test"});
        self.as_boss("POST", "/api/agents/questions/answer", Some(&body)).await
    }
}

#[tokio::test]
async fn sessions_from_before_a_restart_cannot_answer_once_approvals_is_off() {
    let home = tempfile::tempdir().expect("tempdir");
    let _cleanup = common::RunsCleanupGuard::new(home.path());
    let dir = |name: &str| {
        let dir = home.path().join(name);
        std::fs::create_dir_all(&dir).expect("a directory");
        dir
    };
    let (token, root) = home_of_boss(home.path()).await;

    let bin = dir("asking-bin");
    std::fs::write(bin.join("claude"), ASKING_CLAUDE).expect("the CLI");
    std::fs::set_permissions(bin.join("claude"), std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());

    // On, as it is when nobody says anything: one session answers another.
    let before = Server::start(home.path(), &token, &[("PATH", &path)]).await;
    let mut sessions = Vec::new();
    for (name, prompt) in [
        ("first", "please run a tool"),
        ("tool", "please run a tool"),
        ("question", "please ask a question"),
    ] {
        let (status, started) = before.start_in(&dir(name), prompt, None).await;
        assert_eq!(status, 200, "{started}");
        // What the real CLI writes, and a person's routes look the session up by.
        let opening = json!({"type": "user", "cwd": dir(name).to_string_lossy(), "timestamp": "2026-12-03T10:00:00.000Z",
            "message": {"role": "user", "content": prompt}});
        common::seed_transcript(&root, &format!("-{name}"), started["id"].as_str().expect("an id"), &[opening]);
        sessions.push(started["ref"].as_str().expect("a ref").to_string());
    }
    let [first, tool, question] = sessions.as_slice() else {
        panic!("three sessions")
    };
    before.pending(3).await;
    let (status, body) = before.answer_tool(first, "req-first", "allow").await;
    assert_eq!(status, 200, "{body}");
    common::wait_for("the first session's answer", Duration::from_secs(10), || {
        answered(&dir("first")).len() == 1
    })
    .await;
    assert_eq!(answered(&dir("first"))[0]["response"]["response"]["behavior"], "allow");
    let (status, body) = before.start_in(&dir("skips"), "hello", Some("bypassPermissions")).await;
    assert_eq!(status, 200, "{body}");
    before.spawned.kill().await;

    // Off. The two that wait are the same processes, and `boss` holds the same
    // token.
    let after = Server::start(home.path(), &token, &[("PATH", &path), ("APP_AGENTS__APPROVALS", "off")]).await;
    let listed = after.pending(2).await;
    assert_eq!(listed["permissions"][0]["ref"], json!(tool), "{listed}");
    assert_eq!(listed["questions"][0]["ref"], json!(question), "{listed}");
    for (status, body) in [
        after.answer_tool(tool, "req-tool", "allow").await,
        after.answer_tool(tool, "req-tool", "deny").await,
        after.answer_question(question).await,
        after.start_in(&dir("refused"), "hello", Some("bypassPermissions")).await,
    ] {
        assert_eq!(status, 403, "{body}");
        assert!(
            body["error"].as_str().is_some_and(|said| said.contains("[agents] approvals = \"off\"")),
            "{body}"
        );
    }
    let (status, body) = after.start_in(&dir("asks"), "hello", Some("default")).await;
    assert_eq!(status, 200, "the mode that asks every time: {body}");
    let empty = std::fs::read_dir(dir("refused")).expect("the directory").next().is_none();
    assert!(empty, "no CLI ran there");
    after.pending(2).await;
    assert!(
        answered(&dir("tool")).is_empty() && answered(&dir("question")).is_empty(),
        "neither CLI heard anything"
    );

    // A person answers both, and starts one that skips its checks.
    let (status, body) = after
        .as_person(&format!("/api/sessions/{tool}/permissions/req-tool"), &json!({"optionId": "allow"}))
        .await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = after
        .as_person(
            &format!("/api/sessions/{question}/questions/req-question/answer"),
            &json!({"answers": {"Go on?": "Yes"}}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    common::wait_for("both answers", Duration::from_secs(10), || {
        answered(&dir("tool")).len() == 1 && answered(&dir("question")).len() == 1
    })
    .await;
    assert_eq!(answered(&dir("tool"))[0]["response"]["response"]["behavior"], "allow");
    let (status, body) = after
        .as_person(
            "/api/sessions/new",
            &json!({"source": "claude", "cwd": dir("person").to_string_lossy(), "text": "hello", "permission": "bypassPermissions"}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    after.spawned.kill().await;
}
