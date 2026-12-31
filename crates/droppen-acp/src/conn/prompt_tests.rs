//! More than one `session/prompt` in flight on a connection: every answer
//! comes back under the id its prompt was sent with, once, and in its place
//! among the agent's updates.

use std::collections::HashSet;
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
/// open, twice, then itself; `leave` ends the prompt held open, goes on, and
/// exits; `pause` says so and reads nothing until the file `resume` is there.
/// It outlives its input.
const AGENT: &str = r#"#!/usr/bin/env python3
import json, os, sys, time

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
    elif text == "leave":
        end(held)
        say("went on")
        sys.stdout.flush()
        os._exit(0)
    elif text == "pause":
        say("paused")
        sys.stdout.flush()
        while not os.path.exists("resume"):
            time.sleep(0.01)
        say("resumed")
    sys.stdout.flush()
time.sleep(600)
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

async fn try_prompt(agent: &StartedAcp, text: &str) -> Result<PromptId, String> {
    let content = vec![WireContentBlock::Text(TextContent::new(text.to_string()))];
    agent.conn.prompt("s", content).await.map_err(|error| error.to_string())
}

async fn prompt(agent: &StartedAcp, text: &str) -> PromptId {
    try_prompt(agent, text).await.expect("sent")
}

/// The prompts the connection waits for the answers to.
fn waiting(agent: &StartedAcp) -> HashSet<PromptId> {
    agent.conn.pending.lock().unwrap_or_else(|e| e.into_inner()).prompts.clone()
}

/// What the next event says, as a test reads it.
#[derive(Debug, PartialEq)]
enum Said {
    Text(String),
    Ended(PromptId, Result<StopReason, String>),
    Closed,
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
        Some(Event::Closed) => Said::Closed,
        None => panic!("the agent went away"),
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

/// An agent that exits answers nothing more: what it said before comes in the
/// order it said it, then its end, and no answer is made up for the prompt it
/// left open.
#[tokio::test]
async fn an_agent_that_exits_ends_the_prompts_it_answered_and_no_other() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut agent = launch(dir.path()).await;

    let first = prompt(&agent, "hold").await;
    assert_eq!(next(&mut agent).await, Said::Text("held".into()));
    prompt(&agent, "leave").await;

    assert_eq!(next(&mut agent).await, Said::Ended(first, Ok(StopReason::EndTurn)));
    assert_eq!(next(&mut agent).await, Said::Text("went on".into()));
    assert_eq!(next(&mut agent).await, Said::Closed);
    assert!(agent.conn.events.recv().await.is_none(), "its end is the last thing told");
    assert_eq!(waiting(&agent), HashSet::new());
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
    let failed = try_prompt(&agent, "more").await.expect_err("its input is closed");
    assert_eq!(failed, "the agent closed its input");
    assert_eq!(waiting(&agent), HashSet::from([first]), "the agent is still there");
    agent.end().await;
}

/// A prompt the agent stops reading part way is not waited for, and is the
/// last thing it is sent: anything more would run into the part it has.
#[tokio::test]
async fn a_prompt_that_broke_off_part_way_is_the_last_one_sent() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut agent = launch(dir.path()).await;
    let paused = prompt(&agent, "pause").await;
    assert_eq!(next(&mut agent).await, Said::Text("paused".into()));

    let failed = try_prompt(&agent, &"long ".repeat(400_000)).await.expect_err("more than a pipe holds");
    assert_eq!(failed, "the agent did not read its input within 5s");
    assert_eq!(waiting(&agent), HashSet::from([paused.clone()]));

    let failed = try_prompt(&agent, "hold").await.expect_err("its input is closed");
    assert_eq!(failed, "the agent closed its input");
    assert_eq!(waiting(&agent), HashSet::from([paused]));
    agent.end().await;
}

/// A prompt the agent has read nothing of when time runs out is not waited
/// for either, but left nothing behind: the next is sent as ever.
#[tokio::test]
async fn a_prompt_none_of_which_was_sent_leaves_the_connection_as_it_was() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut agent = launch(dir.path()).await;
    let mut sent = HashSet::from([prompt(&agent, "pause").await]);
    assert_eq!(next(&mut agent).await, Said::Text("paused".into()));

    // The pipe takes a line this short whole or not at all.
    let failed = loop {
        match try_prompt(&agent, "fill").await {
            Ok(id) => sent.insert(id),
            Err(failed) => break failed,
        };
    };
    assert_eq!(failed, "the agent did not read its input within 5s");
    assert_eq!(waiting(&agent), sent);

    std::fs::write(dir.path().join("resume"), "").expect("resume");
    assert_eq!(next(&mut agent).await, Said::Text("resumed".into()));
    let first = prompt(&agent, "hold").await;
    assert_eq!(next(&mut agent).await, Said::Text("held".into()));
    let last = prompt(&agent, "end").await;
    assert_eq!(next(&mut agent).await, Said::Ended(first, Ok(StopReason::EndTurn)));
    assert_eq!(next(&mut agent).await, Said::Ended(last, Ok(StopReason::EndTurn)));
    assert_eq!(waiting(&agent), sent);
    agent.end().await;
}
