//! Status receipts, end to end: a real server, the fake `claude` on both ends,
//! and the receipt read back from what the watching session's CLI was handed.
//!
//! The worker's turn ends the way it does for a real CLI — a `result`, or the
//! process dying mid-turn with its last words on stderr — and the receipt has
//! to travel the whole way: the driver's alert, the watch store, the bus's
//! delivery, and a spawn of the watcher's own CLI to read it.

use crate::support;

use std::time::Duration;

use serde_json::{json, Value};
use support::{common, plan_dying_cli, plan_held_cli, prompts, release_turn, wait_for_prompts, Probe};

const LEADER_ID: &str = "dddddddd-1111-4111-8111-dddddddddddd";
const WATCHED_ID: &str = "dddddddd-2222-4222-8222-dddddddddddd";
const INBOX_ID: &str = "dddddddd-3333-4333-8333-dddddddddddd";

/// A directory of its own for a watching session, so its CLI's stdin log is
/// only ever its own.
fn own_dir(probe: &Probe, name: &str) -> std::path::PathBuf {
    let dir = probe.home.join(name);
    std::fs::create_dir_all(&dir).expect("session dir");
    dir
}

/// Start a worker in the probe's workspace from `caller`, over the bus.
async fn start_worker(probe: &Probe, caller: &str) -> String {
    let (status, started) = probe
        .send_as_agent(
            caller,
            "POST",
            "/api/agents/sessions",
            json!({ "cwd": probe.workspace().to_string_lossy(), "initialPrompt": "Fix the build" }),
        )
        .await;
    assert_eq!(status, 200, "{started}");
    started["id"].as_str().expect("id").to_string()
}

/// Give `id` the transcript a real claude would have written by its turn's end.
fn write_turn(probe: &Probe, id: &str, said: &str) {
    let cwd = probe.workspace().to_string_lossy().into_owned();
    common::seed_transcript(
        &probe.managed_root(),
        "-workspace",
        id,
        &[
            json!({
                "type": "user",
                "cwd": cwd,
                "timestamp": "2026-11-29T10:00:00.000Z",
                "message": {"content": [{"type": "text", "text": "Fix the build"}]},
            }),
            json!({
                "type": "assistant",
                "cwd": cwd,
                "timestamp": "2026-11-29T10:00:05.000Z",
                "message": {"role": "assistant", "content": [{"type": "text", "text": said}]},
            }),
        ],
    );
}

/// `caller` subscribes to `target`'s `events`, over the bus.
async fn subscribe(probe: &Probe, caller: &str, target: &str, events: Value) -> (u16, Value) {
    probe
        .send_as_agent(
            caller,
            "POST",
            "/api/agents/status/subscribe",
            json!({ "target": target, "events": events }),
        )
        .await
}

/// Let anything a receipt could still cause land, then read what `dir`'s CLI got.
async fn settled_prompts(dir: &std::path::Path) -> Vec<String> {
    tokio::time::sleep(Duration::from_millis(500)).await;
    prompts(dir)
}

#[tokio::test]
async fn a_started_worker_tells_its_leader_when_its_turn_ends() {
    let probe = Probe::start().await;
    let leader_dir = own_dir(&probe, "leader");
    probe.seed_session(&probe.managed_root(), LEADER_ID, &leader_dir);
    plan_held_cli(&probe.workspace());

    let worker = start_worker(&probe, LEADER_ID).await;
    write_turn(&probe, &worker, "The build is green again.");
    release_turn(&probe.workspace());

    let receipts = wait_for_prompts(&leader_dir, 1).await;
    let receipt = &receipts[0];
    assert!(
        receipt.starts_with(&format!(
            "<cross-session-message from=\"droppen\" from-name=\"Droppen\" kind=\"status\" event=\"turn_end\" subject=\"claude/{worker}\""
        )),
        "{receipt}"
    );
    assert!(receipt.contains(" status=\"idle\" "), "{receipt}");
    assert!(receipt.contains(&format!("\n\n<status-receipt>\n<session ref=\"claude/{worker}\"")), "{receipt}");
    assert!(receipt.contains("\n<state event=\"turn_end\" status=\"idle\" for=\""), "{receipt}");
    assert!(
        receipt.contains("\n<last-line truncated=\"false\">The build is green again.</last-line>\n</status-receipt>\n"),
        "{receipt}"
    );

    // The receipt was the leader's turn; nothing watches the leader, and the
    // worker's one turn is one receipt.
    probe.wait_for_injection("claude", LEADER_ID).await;
    assert_eq!(settled_prompts(&leader_dir).await.len(), 1);
    probe.stop().await;
}

#[tokio::test]
async fn a_worker_whose_cli_dies_on_a_usage_limit_tells_its_leader_once() {
    let probe = Probe::start().await;
    let leader_dir = own_dir(&probe, "leader");
    probe.seed_session(&probe.managed_root(), LEADER_ID, &leader_dir);
    // The turn dies at once, likely before `start_session` has written the
    // worker's lineage down: the receipt has to wait for it rather than be lost.
    plan_dying_cli(&probe.workspace(), "You've hit your session limit · resets 2:30am (Asia/Tokyo)\n", 3);

    let worker = start_worker(&probe, LEADER_ID).await;

    let receipts = wait_for_prompts(&leader_dir, 1).await;
    let receipt = &receipts[0];
    assert!(receipt.contains(&format!(" event=\"error\" subject=\"claude/{worker}\"")), "{receipt}");
    assert!(receipt.contains(" status=\"error\" error=\"usage_limit\" "), "{receipt}");
    let error = receipt.split_once("\n<error kind=\"usage_limit\">").map(|(_, rest)| rest).unwrap_or_default();
    assert!(error.contains("You've hit your session limit") && error.contains("</error>\n"), "{receipt}");
    assert!(!receipt.contains("<last-line"), "{receipt}");

    probe.wait_for_injection("claude", LEADER_ID).await;
    assert_eq!(settled_prompts(&leader_dir).await.len(), 1, "one failure, one receipt");
    probe.stop().await;
}

#[tokio::test]
async fn an_inbox_hears_only_the_events_it_subscribed_to() {
    let probe = Probe::start().await;
    let workspace = probe.workspace();
    let inbox_dir = own_dir(&probe, "inbox");
    probe.seed_session(&probe.managed_root(), WATCHED_ID, &workspace);
    probe.seed_session(&probe.managed_root(), INBOX_ID, &inbox_dir);
    let (status, refused) = subscribe(&probe, INBOX_ID, &format!("claude/{INBOX_ID}"), json!(["error"])).await;
    assert_eq!(status, 400, "never yourself: {refused}");
    let (status, picked) = subscribe(&probe, INBOX_ID, &format!("claude/{WATCHED_ID}"), json!(["error"])).await;
    assert_eq!(status, 200, "{picked}");
    assert_eq!(picked["events"], json!(["error"]));
    assert_eq!(picked["reportTo"], false);

    // A clean turn: not an event the inbox chose.
    probe
        .send_ok(
            "POST",
            &format!("/api/sessions/claude/{WATCHED_ID}/message"),
            json!({"text": "carry on"}),
            200,
        )
        .await;
    probe.wait_for_injection("claude", WATCHED_ID).await;
    assert!(settled_prompts(&inbox_dir).await.is_empty(), "turn_end was not chosen");

    // A turn whose CLI dies: an error. (Its stderr was read when it started,
    // before this plan, so the reason is the exit alone.)
    plan_dying_cli(&workspace, "", 3);
    probe
        .send_ok(
            "POST",
            &format!("/api/sessions/claude/{WATCHED_ID}/message"),
            json!({"text": "once more"}),
            200,
        )
        .await;
    let receipts = wait_for_prompts(&inbox_dir, 1).await;
    assert!(
        receipts[0].contains(&format!(" event=\"error\" subject=\"claude/{WATCHED_ID}\"")),
        "{}",
        receipts[0]
    );
    assert!(receipts[0].contains(" error=\"process_exit\" "), "{}", receipts[0]);
    assert!(receipts[0].contains("\n<error kind=\"process_exit\">claude exited with code 3 "), "{}", receipts[0]);

    probe.wait_for_injection("claude", INBOX_ID).await;
    assert_eq!(settled_prompts(&inbox_dir).await.len(), 1);
    probe.stop().await;
}

/// How many messages wait at `session`'s resident, as `read_session` says.
async fn queued_at(probe: &Probe, reader: &str, session: &str) -> usize {
    let (status, read) = probe
        .send_as_agent(reader, "GET", &format!("/api/agents/transcript?target=claude/{session}"), json!({}))
        .await;
    assert_eq!(status, 200, "{read}");
    read["queuedMessages"].as_array().map_or(0, Vec::len)
}

/// R1 over the real bus: Inbox → Leader → Worker, four rounds and a last one.
/// Each round the Worker's turn ends, its receipt starts a Leader turn, and
/// inside that turn — held, so the test can act as the Leader's tools would —
/// the Leader hands the Worker its next task; the Worker's next receipt queues
/// behind it. In the last round the Leader hands out nothing. The Inbox hears
/// the Leader's opening turn, from before it had a Worker, and then exactly
/// once more: after the last round. The Leader's sends are never refused.
#[tokio::test]
async fn an_inbox_hears_its_leader_once_after_the_last_round_of_a_three_level_chain() {
    let probe = Probe::start().await;
    let inbox_dir = own_dir(&probe, "inbox");
    let leader_dir = own_dir(&probe, "leader");
    probe.seed_session(&probe.managed_root(), INBOX_ID, &inbox_dir);

    let (status, started) = probe
        .send_as_agent(
            INBOX_ID,
            "POST",
            "/api/agents/sessions",
            json!({ "cwd": leader_dir.to_string_lossy(), "initialPrompt": "Lead the build fix" }),
        )
        .await;
    assert_eq!(status, 200, "{started}");
    let leader = started["id"].as_str().expect("leader id").to_string();
    wait_for_prompts(&inbox_dir, 1).await;

    plan_held_cli(&leader_dir);
    let worker = start_worker(&probe, &leader).await;
    for round in 1..=4 {
        // The leader's turn on the worker's latest receipt is running.
        wait_for_prompts(&leader_dir, round + 1).await;
        let (status, sent) = probe
            .send_as_agent(
                &leader,
                "POST",
                "/api/agents/send",
                json!({ "target": format!("claude/{worker}"), "message": format!("task {round}") }),
            )
            .await;
        assert_eq!(status, 200, "round {round}: {sent}");
        assert_eq!(sent["hop"], 1, "the leader's streak is its own: {sent}");
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while queued_at(&probe, INBOX_ID, &leader).await < 1 {
            assert!(std::time::Instant::now() < deadline, "round {round}: the worker's receipt never queued");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        release_turn(&leader_dir);
    }
    // The last round: the leader's turn on the fourth receipt hands out nothing.
    wait_for_prompts(&leader_dir, 6).await;
    assert_eq!(
        prompts(&inbox_dir).len(),
        1,
        "nothing reached the inbox while the worker had work in hand"
    );
    release_turn(&leader_dir);

    let heard = wait_for_prompts(&inbox_dir, 2).await;
    assert!(
        heard[1].contains(&format!(" event=\"turn_end\" subject=\"claude/{leader}\"")),
        "{}",
        heard[1]
    );
    assert_eq!(settled_prompts(&inbox_dir).await.len(), 2, "once, after the last round");
    probe.stop().await;
}

#[tokio::test]
async fn subscribe_status_http_accepts_and_validates_waiting_after_seconds() {
    let probe = Probe::start().await;
    let workspace = probe.workspace();
    let inbox_dir = own_dir(&probe, "inbox");
    probe.seed_session(&probe.managed_root(), WATCHED_ID, &workspace);
    probe.seed_session(&probe.managed_root(), INBOX_ID, &inbox_dir);

    // Wildcard with explicit waitingAfterSeconds echoes effective seconds.
    let (status, wc) = probe
        .send_as_agent(
            INBOX_ID,
            "POST",
            "/api/agents/status/subscribe",
            json!({ "target": "*", "events": ["waiting"], "waitingAfterSeconds": 60 }),
        )
        .await;
    assert_eq!(status, 200, "{wc}");
    assert_eq!(wc["waitingAfterSeconds"], 60);

    // Single-session omitting waitingAfterSeconds inherits wildcard's 60s.
    let (status, inherited) = subscribe(&probe, INBOX_ID, &format!("claude/{WATCHED_ID}"), json!(["waiting"])).await;
    assert_eq!(status, 200, "{inherited}");
    assert_eq!(inherited["waitingAfterSeconds"], 60);

    // Single-session explicit waitingAfterSeconds overrides wildcard.
    let (status, explicit) = probe
        .send_as_agent(
            INBOX_ID,
            "POST",
            "/api/agents/status/subscribe",
            json!({ "target": format!("claude/{WATCHED_ID}"), "events": ["waiting"], "waitingAfterSeconds": 20 }),
        )
        .await;
    assert_eq!(status, 200, "{explicit}");
    assert_eq!(explicit["waitingAfterSeconds"], 20);

    // Validation failures return 400.
    for body in [
        json!({ "target": format!("claude/{WATCHED_ID}"), "events": ["waiting"], "waitingAfterSeconds": 9 }),
        json!({ "target": format!("claude/{WATCHED_ID}"), "events": ["waiting"], "waitingAfterSeconds": 86401 }),
        json!({ "target": format!("claude/{WATCHED_ID}"), "events": ["waiting"], "waitingAfterSeconds": 12.5 }),
        json!({ "target": format!("claude/{WATCHED_ID}"), "events": ["error"], "waitingAfterSeconds": 30 }),
    ] {
        let (status, rejected) = probe.send_as_agent(INBOX_ID, "POST", "/api/agents/status/subscribe", body).await;
        assert_eq!(status, 400, "{rejected}");
    }

    probe.stop().await;
}
