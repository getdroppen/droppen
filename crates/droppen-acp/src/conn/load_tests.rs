//! Reopening a session: a replay longer than the event channel, and which
//! failed reopens are the agent's own refusal ([`super::refused_reopen`]).

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use agent_client_protocol_schema::v1::{ContentBlock as WireContentBlock, TextContent};
use droppen_base::process_env::clean_env_bare;
use droppen_instance::paths::Paths;
use droppen_provider::{ExtraMcp, InjectError};

use super::{refused_reopen, Event, EVENT_CHANNEL_CAPACITY};
use crate::client::FsGuard;
use crate::launch::{launch_acp, LaunchSpec, StartedAcp};
use crate::mcp::{open_with_extra, OpenRequest};
use crate::protocol::{ContentBlock, SessionUpdate, StopReason};

/// More updates than the channel between the reader and the driver holds.
const REPLAYED: usize = EVENT_CHANNEL_CAPACITY + 204;

/// An agent whose answer to `session/load` depends on the session asked for:
/// `long` replays [`REPLAYED`] updates first, `missing` is refused, `crash`
/// exits (saying, on stderr, what a refusal would), `hang` never answers.
/// `FAKE_NO_LOAD` makes it an agent that cannot reopen sessions at all. A
/// prompt is answered with three updates and the end of the turn.
fn fake_agent(dir: &Path) -> std::path::PathBuf {
    let script = dir.join("load-agent");
    std::fs::write(
        &script,
        format!(
            r#"#!/usr/bin/env python3
import json, os, sys, time

REPLAYED = {REPLAYED}

def send(message):
    sys.stdout.write(json.dumps(message) + "\n")

def update(sid, text):
    send({{"jsonrpc": "2.0", "method": "session/update", "params": {{"sessionId": sid, "update": {{"sessionUpdate": "agent_message_chunk", "content": {{"type": "text", "text": text}}}}}}}})

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    method, req_id, params = msg.get("method"), msg.get("id"), msg.get("params", {{}})
    if method == "initialize":
        can_load = not os.environ.get("FAKE_NO_LOAD")
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{"protocolVersion": 1, "agentCapabilities": {{"loadSession": can_load}}}}}})
    elif method == "session/load":
        sid = params.get("sessionId", "")
        if sid == "long":
            for i in range(REPLAYED):
                update(sid, f"replayed {{i}}")
            send({{"jsonrpc": "2.0", "id": req_id, "result": {{}}}})
        elif sid == "missing":
            send({{"jsonrpc": "2.0", "id": req_id, "error": {{"code": -32000, "message": "conversation missing not found"}}}})
        elif sid == "crash":
            sys.stderr.write("session/load failed: a line of the agent's own log\n")
            sys.stderr.flush()
            sys.exit(3)
        elif sid == "hang":
            time.sleep(30)
    elif method == "session/prompt":
        sid = params.get("sessionId", "")
        for word in ("one", "two", "three"):
            update(sid, word)
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{"stopReason": "end_turn"}}}})
    sys.stdout.flush()
"#
        ),
    )
    .expect("write the fake agent");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    script
}

async fn launch(script: &Path, dir: &Path, no_load: bool) -> StartedAcp {
    let mut env = clean_env_bare();
    if no_load {
        env.insert("FAKE_NO_LOAD".into(), "1".into());
    }
    launch_acp(LaunchSpec {
        label: "Fake",
        program: script.to_str().expect("utf8"),
        args: &[],
        workdir: dir,
        base_env: env,
        fallback_env: None,
        not_found_error: None,
        install_hint: None,
        guard: FsGuard::of(&Paths::new(dir.to_path_buf())),
    })
    .await
    .expect("launch the fake agent")
}

fn text_of(update: &SessionUpdate) -> &str {
    match update {
        SessionUpdate::AgentMessageChunk(chunk) => match &chunk.content {
            ContentBlock::Text { text } => text,
            other => panic!("not text: {other:?}"),
        },
        other => panic!("not a message chunk: {other:?}"),
    }
}

/// The reader does not wait for anybody to take a reload's updates off the
/// channel before it reads the answer, so a history longer than the channel
/// reopens at once, whole and in order — and the turn after it reads as any
/// other, its updates before its end.
#[tokio::test]
async fn a_replay_longer_than_the_event_channel_reopens_and_the_next_turn_reads_whole() {
    let dir = tempfile::tempdir().expect("tempdir");
    let script = fake_agent(dir.path());
    let mut started = launch(&script, dir.path(), false).await;

    let began = Instant::now();
    let opened = tokio::time::timeout(
        Duration::from_secs(20),
        started
            .conn
            .open(Some("long"), dir.path(), Vec::new(), Vec::new(), Duration::from_secs(20)),
    )
    .await
    .expect("the reload stalled: the reader is held up by the replay it sent")
    .expect("reopened");
    let took = began.elapsed();
    assert!(took < Duration::from_secs(10), "a reload of {REPLAYED} updates took {took:?}");

    assert_eq!(opened.id, "long");
    assert_eq!(opened.replay.len(), REPLAYED, "every replayed update, none left behind");
    assert_eq!(text_of(&opened.replay[0]), "replayed 0");
    assert_eq!(text_of(&opened.replay[REPLAYED - 1]), format!("replayed {}", REPLAYED - 1));
    assert!(
        opened
            .replay
            .iter()
            .enumerate()
            .all(|(i, update)| text_of(update) == format!("replayed {i}")),
        "in the order they were sent"
    );
    assert!(started.conn.events.try_recv().is_err(), "nothing of the replay is left for the driver");

    started
        .conn
        .prompt("long", vec![WireContentBlock::Text(TextContent::new("next".to_string()))])
        .await
        .expect("prompt");
    let mut said = Vec::new();
    let ended = loop {
        match tokio::time::timeout(Duration::from_secs(10), started.conn.events.recv())
            .await
            .expect("the turn after the reload")
        {
            Some(Event::Update(note)) => said.push(text_of(&note.update).to_string()),
            Some(Event::Prompted(ended)) => break ended.expect("the turn ended"),
            Some(Event::Closed) | None => panic!("the agent went away"),
        }
    };
    assert_eq!(said, ["one", "two", "three"], "the turn's updates, before its end");
    assert_eq!(ended.stop_reason, StopReason::EndTurn);
    started.end().await;
}

/// Open `id` the way a provider reopens a session, and say what failed.
async fn reopen(script: &Path, dir: &Path, id: &str, no_load: bool) -> InjectError {
    let started = launch(script, dir, no_load).await;
    let request = OpenRequest {
        agent_id: "fake",
        agent_name: "Fake",
        workdir: dir,
        reopen: Some(id),
        mcp_servers: Vec::new(),
        extra: ExtraMcp {
            servers: Vec::new(),
            lease: None,
        },
    };
    let restart = || async { Err(InjectError::message("not restarted")) };
    let try_timeout = Duration::from_millis(500);
    match open_with_extra(started, request, try_timeout, try_timeout, restart, str::to_owned).await {
        Ok(_) => panic!("{id} reopened"),
        Err(error) => error,
    }
}

/// Only the agent's own answer that it will not reopen the session is a
/// refusal; running out of time, or the agent exiting, is not — even with
/// what a refusal says sitting in the agent's stderr below the reason.
#[tokio::test]
async fn only_the_agents_own_answer_is_a_refused_reopen() {
    let dir = tempfile::tempdir().expect("tempdir");
    let script = fake_agent(dir.path());

    let missing = reopen(&script, dir.path(), "missing", false).await;
    assert!(refused_reopen(&missing), "refused: {missing}");
    let unable = reopen(&script, dir.path(), "anything", true).await;
    assert!(refused_reopen(&unable), "cannot reopen at all: {unable}");

    let crashed = reopen(&script, dir.path(), "crash", false).await;
    assert!(
        crashed.to_string().contains("session/load failed: a line"),
        "the stderr tail is there: {crashed}"
    );
    assert!(!refused_reopen(&crashed), "exited: {crashed}");
    let late = reopen(&script, dir.path(), "hang", false).await;
    assert!(!refused_reopen(&late), "out of time: {late}");
    assert!(!refused_reopen(&InjectError::message("the agent did not read its input within 30s")));
}
