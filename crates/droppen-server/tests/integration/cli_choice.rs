//! What a Claude Code or Codex session runs on, end to end: read back out of
//! its transcript however far behind the end that was written, and answered by
//! `start_session` as the CLI itself says it.

use crate::support;

use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use support::{common, Probe};

const LEADER_ID: &str = "eeeeeeee-1111-4111-8111-eeeeeeeeeeee";
const CLAUDE_ID: &str = "eeeeeeee-2222-4222-8222-eeeeeeeeeeee";
const CODEX_ID: &str = "eeeeeeee-3333-4333-8333-eeeeeeeeeeee";
/// The id the fake Codex gives a second thread, when told to.
const SECOND_THREAD: &str = "0199c1a1-2b3c-4d5e-8f60-998877665544";
/// And a third.
const THIRD_THREAD: &str = "0199c1a1-2b3c-4d5e-8f60-aabbccddeeff";

/// A directory of its own under the probe's home.
fn own_dir(probe: &Probe, name: &str) -> PathBuf {
    let dir = probe.home.join(name);
    std::fs::create_dir_all(&dir).expect("dir");
    dir
}

/// Record a Codex thread as one this server created, as the server would.
fn own_codex_session(home: &Path, id: &str) {
    let paths = droppen_instance::paths::Paths::new(home.to_path_buf());
    droppen_instance::db::at(paths.instance_db())
        .write(|tx| tx.execute("INSERT OR IGNORE INTO owned_sessions (source, session_id) VALUES ('codex', ?1)", (id,)))
        .expect("seed the ownership registry");
}

/// `start_session` from the leader, with `body`'s fields over the defaults.
async fn start_session(probe: &Probe, cwd: &Path, body: Value) -> Value {
    let mut request = json!({"cwd": cwd.to_string_lossy(), "initialPrompt": "go", "statusReceipts": false});
    request.as_object_mut().expect("object").extend(body.as_object().expect("object").clone());
    let (status, started) = probe.send_as_agent(LEADER_ID, "POST", "/api/agents/sessions", request).await;
    assert_eq!(status, 200, "{started:#}");
    started
}

/// A Claude session whose last assistant entry is far behind the end — past a
/// tool result of MBs — and followed by the CLI's own `<synthetic>` notice
/// still says what it ran: not the notice's "model", and not nothing, which
/// would leave the composer on a default the next message switches it to.
#[tokio::test]
async fn a_long_claude_session_still_says_what_it_runs() {
    let probe = Probe::start().await;
    let cwd = probe.workspace().to_string_lossy().into_owned();
    common::seed_transcript(
        &probe.managed_root(),
        "-workspace",
        CLAUDE_ID,
        &[
            json!({"type": "user", "cwd": cwd, "timestamp": "2026-11-29T10:00:00.000Z", "permissionMode": "plan",
                   "message": {"content": [{"type": "text", "text": "go"}]}}),
            json!({"type": "assistant", "cwd": cwd, "timestamp": "2026-11-29T10:00:05.000Z", "effort": "xhigh",
                   "message": {"model": "claude-opus-5", "content": [{"type": "text", "text": "on it"}]}}),
            json!({"type": "user", "cwd": cwd, "timestamp": "2026-11-29T10:00:06.000Z",
                   "message": {"content": [{"type": "tool_result", "tool_use_id": "t", "content": "x".repeat(2 * 1024 * 1024)}]}}),
            json!({"type": "assistant", "cwd": cwd, "timestamp": "2026-11-29T10:00:07.000Z",
                   "message": {"model": "<synthetic>", "content": [{"type": "text", "text": "You've hit your limit"}]}}),
        ],
    );
    let detail = probe.get_json(&format!("/api/sessions/claude/{CLAUDE_ID}")).await;
    let choice = &detail["cliChoice"];
    assert_eq!((&choice["model"], &choice["effort"], &choice["permission"]), (&json!("claude-opus-5"), &json!("xhigh"), &json!("plan")), "{choice:#}");
    probe.stop().await;
}

/// A Codex session writes what a turn runs on only as the turn starts: a
/// turn's MBs of output after it do not lose it.
#[tokio::test]
async fn a_long_codex_session_still_says_what_it_runs() {
    let probe = Probe::start().await;
    let cwd = probe.workspace().to_string_lossy().into_owned();
    own_codex_session(&probe.home, CODEX_ID);
    let dir = probe.home.join(".codex/sessions/2026/05/09");
    std::fs::create_dir_all(&dir).expect("rollout dir");
    let lines = [
        json!({"type": "session_meta", "timestamp": "2026-05-09T16:39:49.000Z", "payload": {"id": CODEX_ID, "cwd": cwd}}),
        json!({"type": "turn_context", "timestamp": "2026-05-09T16:39:50.000Z",
               "payload": {"model": "gpt-5.5", "effort": "high", "approval_policy": "never", "sandbox_policy": {"type": "workspace-write"}}}),
        json!({"type": "response_item", "timestamp": "2026-05-09T16:39:51.000Z",
               "payload": {"type": "function_call_output", "output": "x".repeat(3 * 1024 * 1024)}}),
    ];
    let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
    std::fs::write(dir.join(format!("rollout-2026-05-09T16-39-49-{CODEX_ID}.jsonl")), text).expect("seed rollout");
    let detail = probe.get_json(&format!("/api/sessions/codex/{CODEX_ID}")).await;
    let choice = &detail["cliChoice"];
    assert_eq!((&choice["model"], &choice["effort"], &choice["permission"]), (&json!("gpt-5.5"), &json!("high"), &json!("auto")), "{choice:#}");
    probe.stop().await;
}

/// `start_session` answers for a Claude Code session with the model its CLI
/// names the process' own — an alias resolved — confirmed as the model only:
/// the CLI names no effort, which is the one it was started with, and none for
/// a model that takes none. A CLI that names no model leaves it what was
/// picked, unconfirmed.
#[tokio::test]
async fn start_session_answers_with_the_model_the_claude_cli_names() {
    let probe = Probe::start().await;
    let leader_dir = own_dir(&probe, "leader");
    probe.seed_session(&probe.managed_root(), LEADER_ID, &leader_dir);

    let named = own_dir(&probe, "named");
    std::fs::write(named.join("init_model.txt"), "claude-opus-5-20261101\n").expect("init_model.txt");
    let started = start_session(&probe, &named, json!({"model": "opus", "effort": "high"})).await;
    assert_eq!(
        (&started["model"], &started["effort"], &started["modelConfirmed"], &started["choiceConfirmed"]),
        (&json!("claude-opus-5-20261101"), &json!("high"), &json!(true), &json!(false)),
        "{started:#}"
    );

    // The fake names the model it was asked for, as the CLI does an id.
    let asked = own_dir(&probe, "asked");
    let started = start_session(&probe, &asked, json!({"model": "claude-sonnet-5"})).await;
    assert_eq!((&started["model"], &started["modelConfirmed"]), (&json!("claude-sonnet-5"), &json!(true)), "{started:#}");

    // Haiku takes no effort: one it was handed is not what it runs at.
    let haiku = own_dir(&probe, "haiku");
    std::fs::write(haiku.join("init_model.txt"), "claude-haiku-4-5\n").expect("init_model.txt");
    let started = start_session(&probe, &haiku, json!({"model": "haiku", "effort": "high"})).await;
    assert_eq!(
        (&started["model"], &started["effort"], &started["modelConfirmed"]),
        (&json!("claude-haiku-4-5"), &Value::Null, &json!(true)),
        "{started:#}"
    );

    // Asked for none, it names none — once the wait is over: nothing is made up.
    let unnamed = own_dir(&probe, "unnamed");
    let started = start_session(&probe, &unnamed, json!({})).await;
    assert_eq!(
        (&started["model"], &started["modelConfirmed"], &started["choiceConfirmed"]),
        (&Value::Null, &json!(false), &json!(false)),
        "{started:#}"
    );
    probe.stop().await;
}

/// `start_session` answers for a Codex session with what its first turn says
/// it runs on — the turn's picks, or the thread's own settings — confirmed;
/// with no turn to say so by the end of its wait, with the picks over the
/// thread's own settings, unconfirmed.
#[tokio::test]
async fn start_session_answers_with_what_the_first_codex_turn_runs() {
    let probe = Probe::start().await;
    let leader_dir = own_dir(&probe, "leader");
    probe.seed_session(&probe.managed_root(), LEADER_ID, &leader_dir);

    let picked = own_dir(&probe, "picked");
    std::fs::write(picked.join("codex-rollout.txt"), "").expect("flag");
    let started = start_session(&probe, &picked, json!({"source": "codex", "model": "gpt-5.9", "effort": "high"})).await;
    assert_eq!(
        (&started["model"], &started["effort"], &started["choiceConfirmed"], &started["modelConfirmed"]),
        (&json!("gpt-5.9"), &json!("high"), &json!(true), &json!(true)),
        "{started:#}"
    );

    let defaults = own_dir(&probe, "defaults");
    std::fs::write(defaults.join("codex-rollout.txt"), "").expect("flag");
    std::fs::write(defaults.join("codex-stdout.txt"), format!("{}\n", json!({"thread_id": SECOND_THREAD}))).expect("thread");
    let started = start_session(&probe, &defaults, json!({"source": "codex"})).await;
    assert_eq!(
        (&started["model"], &started["effort"], &started["choiceConfirmed"]),
        (&json!("test-model"), &json!("low"), &json!(true)),
        "the thread's own: {started:#}"
    );

    // No rollout to say what its turn runs on.
    let unsaid = own_dir(&probe, "unsaid");
    std::fs::write(unsaid.join("codex-stdout.txt"), format!("{}\n", json!({"thread_id": THIRD_THREAD}))).expect("thread");
    let started = start_session(&probe, &unsaid, json!({"source": "codex", "effort": "high"})).await;
    assert_eq!(
        (&started["model"], &started["effort"], &started["choiceConfirmed"], &started["modelConfirmed"]),
        (&json!("test-model"), &json!("high"), &json!(false), &json!(false)),
        "the pick over the thread's own: {started:#}"
    );
    probe.stop().await;
}

/// The same, where Codex keeps its thread index, as it does on a machine it
/// runs on: the session is found through it rather than by walking the
/// rollouts.
#[tokio::test]
async fn start_session_finds_the_first_codex_turn_through_the_thread_index() {
    let probe = Probe::start().await;
    let leader_dir = own_dir(&probe, "leader");
    probe.seed_session(&probe.managed_root(), LEADER_ID, &leader_dir);
    std::fs::create_dir_all(probe.home.join(".codex")).expect(".codex");
    rusqlite::Connection::open(probe.home.join(".codex/state_5.sqlite"))
        .expect("state db")
        .execute_batch(
            "CREATE TABLE threads (
                id TEXT PRIMARY KEY, title TEXT, first_user_message TEXT, cwd TEXT,
                git_branch TEXT, updated_at INTEGER, updated_at_ms INTEGER,
                rollout_path TEXT, archived INTEGER, source TEXT, created_at INTEGER
             );",
        )
        .expect("threads");

    let indexed = own_dir(&probe, "indexed");
    std::fs::write(indexed.join("codex-rollout.txt"), "").expect("flag");
    let started = start_session(&probe, &indexed, json!({"source": "codex", "model": "gpt-5.9", "effort": "high"})).await;
    assert_eq!(
        (&started["model"], &started["effort"], &started["choiceConfirmed"]),
        (&json!("gpt-5.9"), &json!("high"), &json!(true)),
        "{started:#}"
    );
    probe.stop().await;
}
