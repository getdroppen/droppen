//! More than one `session/prompt` in flight on a connection: every answer
//! comes back under the id its prompt was sent with, once, and in its place
//! among the agent's updates.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use agent_client_protocol_schema::v1::{ContentBlock as WireContentBlock, TextContent};
use droppen_base::process_env::clean_env_bare;
use droppen_instance::paths::Paths;

use super::{Event, PromptId};
use crate::client::FsGuard;
use crate::launch::{launch_acp, LaunchSpec, StartedAcp};
use crate::protocol::{ContentBlock, SessionUpdate, StopReason};

/// An agent that answers by what the prompt says: `hold` says so and stays
/// open; `more` ends the prompt held open, goes on, then ends itself;
/// `refuse` is answered with an error of its own; `end` ends the prompt held
/// open, twice, then itself.
const AGENT: &str = r#"#!/usr/bin/env python3
import json, sys

held = None

def send(message):
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", **message}) + "\n")

def say(text):
    send({"method": "session/update", "params": {"sessionId": "s", "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}}}})

def end(req_id):
    send({"id": req_id, "result": {"stopReason": "end_turn"}})

for raw in sys.stdin:
    msg = json.loads(raw)
    if msg.get("method") != "session/prompt":
        continue
    text = msg["params"]["prompt"][0]["text"]
    if text == "hold":
        held = msg["id"]
        say("held")
    elif text == "more":
        end(held)
        say("went on")
        end(msg["id"])
    elif text == "refuse":
        send({"id": msg["id"], "error": {"code": -32603, "message": "not now"}})
    elif text == "end":
        end(held)
        end(held)
        end(msg["id"])
    sys.stdout.flush()
"#;

async fn launch(dir: &Path) -> StartedAcp {
    let script = dir.join("prompt-agent");
    std::fs::write(&script, AGENT).expect("write the fake agent");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    launch_acp(LaunchSpec {
        label: "Fake",
        program: script.to_str().expect("utf8"),
        args: &[],
        workdir: dir,
        base_env: clean_env_bare(),
        fallback_env: None,
        not_found_error: None,
        install_hint: None,
        guard: FsGuard::of(&Paths::new(dir.to_path_buf())),
    })
    .await
    .expect("launch the fake agent")
}

async fn prompt(agent: &StartedAcp, text: &str) -> PromptId {
    let content = vec![WireContentBlock::Text(TextContent::new(text.to_string()))];
    agent.conn.prompt("s", content).await.expect("sent")
}

/// What the next event says, as a test reads it.
#[derive(Debug, PartialEq)]
enum Said {
    Text(String),
    Ended(PromptId, Result<StopReason, String>),
}

async fn next(agent: &mut StartedAcp) -> Said {
    let event = tokio::time::timeout(Duration::from_secs(20), agent.conn.events.recv())
        .await
        .expect("the agent said nothing more");
    match event {
        Some(Event::Update(note)) => match note.update {
            SessionUpdate::AgentMessageChunk(chunk) => match chunk.content {
                ContentBlock::Text { text } => Said::Text(text),
                other => panic!("not text: {other:?}"),
            },
            other => panic!("not a message chunk: {other:?}"),
        },
        Some(Event::Prompted { id, result }) => Said::Ended(id, result.map(|answer| answer.stop_reason)),
        Some(Event::Closed) | None => panic!("the agent went away"),
    }
}

/// A second prompt sent while the first is open does not take its place: the
/// first is answered under its own id, before what the agent says after it.
#[tokio::test]
async fn two_prompts_in_flight_are_each_answered_under_their_own_id() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut agent = launch(dir.path()).await;

    let first = prompt(&agent, "hold").await;
    assert_eq!(next(&mut agent).await, Said::Text("held".into()));
    let second = prompt(&agent, "more").await;
    assert_ne!(first, second);

    assert_eq!(next(&mut agent).await, Said::Ended(first, Ok(StopReason::EndTurn)));
    assert_eq!(next(&mut agent).await, Said::Text("went on".into()));
    assert_eq!(next(&mut agent).await, Said::Ended(second, Ok(StopReason::EndTurn)));
    agent.end().await;
}

/// An error answers the prompt it names and no other: the one in flight before
/// it is still waited for. An answer the agent repeats is told once.
#[tokio::test]
async fn an_error_answers_only_its_own_prompt_and_an_answer_counts_once() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut agent = launch(dir.path()).await;

    let first = prompt(&agent, "hold").await;
    assert_eq!(next(&mut agent).await, Said::Text("held".into()));
    let refused = prompt(&agent, "refuse").await;
    assert_eq!(next(&mut agent).await, Said::Ended(refused, Err("not now".into())));

    let last = prompt(&agent, "end").await;
    assert_eq!(next(&mut agent).await, Said::Ended(first, Ok(StopReason::EndTurn)));
    assert_eq!(
        next(&mut agent).await,
        Said::Ended(last, Ok(StopReason::EndTurn)),
        "the first prompt's second answer is nobody's"
    );
    agent.end().await;
}

/// A prompt that was not written is not waited for, and does not touch the
/// one in flight before it.
#[tokio::test]
async fn a_prompt_that_was_not_sent_is_not_waited_for() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut agent = launch(dir.path()).await;
    let first = prompt(&agent, "hold").await;

    agent.conn.close().await;
    let content = vec![WireContentBlock::Text(TextContent::new("more".to_string()))];
    let failed = agent.conn.prompt("s", content).await.expect_err("its input is closed");
    assert_eq!(failed.to_string(), "the agent closed its input");
    let waiting: Vec<PromptId> = agent
        .conn
        .pending
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .prompts
        .iter()
        .cloned()
        .map(PromptId)
        .collect();
    assert_eq!(waiting, [first]);
    agent.end().await;
}
