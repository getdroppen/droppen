//! Reopening a session: a replay longer than the event channel, kept, let go
//! or kept only so far, and which failed reopens are the agent's own refusal
//! ([`super::refused_reopen`]): that it has no such session
//! ([`super::no_such_session`]), or cannot reopen one at all.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use agent_client_protocol_schema::v1::{ContentBlock as WireContentBlock, TextContent};
use droppen_base::process_env::clean_env_bare;
use droppen_instance::paths::Paths;
use droppen_provider::{ExtraMcp, InjectError};

use super::{no_such_session, refused_reopen, Event, EVENT_CHANNEL_CAPACITY, REPLAY_KEPT_MAX};
use crate::client::FsGuard;
use crate::launch::{launch_acp, LaunchSpec, StartedAcp};
use crate::mcp::{open_with_extra, OpenRequest};
use crate::protocol::{ContentBlock, SessionUpdate, StopReason};

/// More updates than the channel between the reader and the driver holds.
const REPLAYED: usize = EVENT_CHANNEL_CAPACITY + 204;

/// More updates than a reopen keeps.
const REPLAYED_PAST_KEPT: usize = REPLAY_KEPT_MAX + 50;

/// Errors an agent may answer `session/load` with: the id that gets it, its
/// code and message, and whether it says there is no such session.
const LOAD_ERRORS: [(&str, i64, &str, bool); 9] = [
    ("gone", -32002, "Resource not found", true),
    ("missing", -32000, "conversation missing not found", true),
    ("named", -32603, "Session 6f1c-77 does not exist", true),
    ("such", -32603, "no such session", true),
    ("internal", -32603, "internal error", false),
    ("locked", -32603, "database is locked while loading the conversation", false),
    ("signed-out", -32000, "Authentication required", false),
    ("limited", -32000, "rate limited: try again in 20s", false),
    ("model", -32603, "failed to load session: model gemini-x not found", false),
];

/// An agent whose answer to `session/load` depends on the session asked for:
/// `long` replays [`REPLAYED`] updates first, `longest`
/// [`REPLAYED_PAST_KEPT`]; the ids of [`LOAD_ERRORS`] are
/// answered with that error; `crash` exits (saying, on stderr, what a refusal
/// would), `hang` never answers.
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
REPLAYED_PAST_KEPT = {REPLAYED_PAST_KEPT}
ERRORS = {errors}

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
        if sid in ("long", "longest"):
            for i in range(REPLAYED if sid == "long" else REPLAYED_PAST_KEPT):
                update(sid, f"replayed {{i}}")
            send({{"jsonrpc": "2.0", "id": req_id, "result": {{}}}})
        elif sid in ERRORS:
            code, message = ERRORS[sid]
            send({{"jsonrpc": "2.0", "id": req_id, "error": {{"code": code, "message": message}}}})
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
"#,
            errors = serde_json::json!(LOAD_ERRORS
                .iter()
                .map(|(id, code, message, _)| (id.to_string(), serde_json::json!([code, message])))
                .collect::<serde_json::Map<_, _>>()),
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
            Some(Event::Prompted { result, .. }) => break result.expect("the turn ended"),
            Some(Event::Closed) | None => panic!("the agent went away"),
        }
    };
    assert_eq!(said, ["one", "two", "three"], "the turn's updates, before its end");
    assert_eq!(ended.stop_reason, StopReason::EndTurn);
    started.end().await;
}

/// A connection told not to keep the replay reads it all the same, so the
/// reopen is as quick and the next turn reads whole, but keeps none of it.
#[tokio::test]
async fn a_replay_not_kept_is_read_and_let_go() {
    let dir = tempfile::tempdir().expect("tempdir");
    let script = fake_agent(dir.path());
    let mut started = launch(&script, dir.path(), false).await;
    started.conn.keep_replay(false);

    let opened = tokio::time::timeout(
        Duration::from_secs(20),
        started
            .conn
            .open(Some("long"), dir.path(), Vec::new(), Vec::new(), Duration::from_secs(20)),
    )
    .await
    .expect("the reload stalled")
    .expect("reopened");
    assert!(opened.replay.is_empty(), "none of it kept: {}", opened.replay.len());
    assert!(started.conn.events.try_recv().is_err(), "nothing of the replay is left for the driver");

    started
        .conn
        .prompt("long", vec![WireContentBlock::Text(TextContent::new("next".to_string()))])
        .await
        .expect("prompt");
    let mut said = Vec::new();
    loop {
        match tokio::time::timeout(Duration::from_secs(10), started.conn.events.recv())
            .await
            .expect("the turn after the reload")
        {
            Some(Event::Update(note)) => said.push(text_of(&note.update).to_string()),
            Some(Event::Prompted { result, .. }) => {
                assert_eq!(result.expect("the turn ended").stop_reason, StopReason::EndTurn);
                break;
            }
            Some(Event::Closed) | None => panic!("the agent went away"),
        }
    }
    assert_eq!(said, ["one", "two", "three"]);
    started.end().await;
}

/// A replay past what a reopen keeps: the first [`REPLAY_KEPT_MAX`] updates,
/// in order; the rest read and let go.
#[tokio::test]
async fn a_replay_past_what_is_kept_keeps_its_start() {
    let dir = tempfile::tempdir().expect("tempdir");
    let script = fake_agent(dir.path());
    let mut started = launch(&script, dir.path(), false).await;

    let opened = tokio::time::timeout(
        Duration::from_secs(30),
        started
            .conn
            .open(Some("longest"), dir.path(), Vec::new(), Vec::new(), Duration::from_secs(30)),
    )
    .await
    .expect("the reload stalled")
    .expect("reopened");
    assert_eq!(opened.replay.len(), REPLAY_KEPT_MAX, "of {REPLAYED_PAST_KEPT}");
    assert_eq!(text_of(&opened.replay[0]), "replayed 0");
    assert_eq!(text_of(&opened.replay[REPLAY_KEPT_MAX - 1]), format!("replayed {}", REPLAY_KEPT_MAX - 1));
    assert!(started.conn.events.try_recv().is_err(), "nothing of the replay is left for the driver");
    started.end().await;
}

/// Open `id` the way a provider reopens a session, and say what failed.
async fn reopen(script: &Path, dir: &Path, id: &str, no_load: bool, try_timeout: Duration) -> InjectError {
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

    let answer_timeout = Duration::from_secs(30);
    for (id, _, message, gone) in LOAD_ERRORS {
        let failed = reopen(&script, dir.path(), id, false, answer_timeout).await;
        assert_eq!(refused_reopen(&failed), gone, "{id}: {failed}");
        assert!(failed.to_string().contains(message), "the agent's words are kept: {failed}");
    }
    let unable = reopen(&script, dir.path(), "anything", true, answer_timeout).await;
    assert!(refused_reopen(&unable), "cannot reopen at all: {unable}");

    let crashed = reopen(&script, dir.path(), "crash", false, answer_timeout).await;
    assert!(
        crashed.to_string().contains("session/load failed: a line"),
        "the stderr tail is there: {crashed}"
    );
    assert!(!refused_reopen(&crashed), "exited: {crashed}");
    let late = reopen(&script, dir.path(), "hang", false, Duration::from_millis(500)).await;
    assert!(!refused_reopen(&late), "out of time: {late}");
    assert!(!refused_reopen(&InjectError::message("the agent did not read its input within 30s")));
}

/// What says there is no such session, and what does not, error by error.
#[test]
fn which_error_answers_say_there_is_no_such_session() {
    let says = |code: i64, message: &str| no_such_session(&serde_json::json!({ "code": code, "message": message }));
    for (_, code, message, gone) in LOAD_ERRORS {
        assert_eq!(says(code, message), gone, "{code} {message}");
    }
    assert!(says(-32002, "anything at all"), "the code is enough");
    for message in [
        "session not found on this account",
        "Conversation \"x-1\" not found",
        "trajectory 42 was not found",
        "Error: unknown session id",
        "the conversation doesn't exist",
    ] {
        assert!(says(-32603, message), "{message}");
    }
    for message in [
        "",
        "not found",
        "timed out loading the conversation",
        "session/load: unknown model",
        "the session was saved by another app and not found in this store's index",
        "could not open the session database: no such file or directory",
    ] {
        assert!(!says(-32603, message), "{message}");
    }
    assert!(!no_such_session(&serde_json::json!("a bare string")));
}
