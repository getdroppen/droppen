//! A session's inputs, end to end: off a real Claude transcript, through the
//! server's router, in the numbering the history route pages in.
//!
//! The unit tests in `droppen-drive`'s `inputs` module pin what counts as an
//! input against items. What only shows from out here is that the CLI's own
//! entries for itself — meta entries, sidechains, tool results, commands,
//! interrupts, background notices, compact summaries — never reach the list,
//! that the indices are the feed's, and that listing marks nothing read.

use crate::common;

use common::TestServer;
use serde_json::{json, Value};

const ID: &str = "55555555-5555-4555-8555-555555555555";

fn user(at: &str, content: Value) -> Value {
    json!({"type": "user", "cwd": "/workspace", "timestamp": at, "message": {"role": "user", "content": content}})
}

fn said(at: &str, text: &str) -> Value {
    user(at, json!([{"type": "text", "text": text}]))
}

fn assistant(at: &str, content: Value) -> Value {
    json!({"type": "assistant", "timestamp": at, "message": {"role": "assistant", "content": content}})
}

/// A transcript holding every kind of user entry a Claude session has.
fn entries() -> Vec<Value> {
    vec![
        // One message in two blocks: the editor's context, then the prompt.
        user(
            "2026-03-01T09:00:00.000Z",
            json!([
                {"type": "text", "text": "<ide_opened_file>The user opened src/parser.rs in the editor.</ide_opened_file>"},
                {"type": "text", "text": "Why does the parser panic on an empty line?"}
            ]),
        ),
        json!({"type": "user", "isMeta": true, "timestamp": "2026-03-01T09:00:00.500Z", "message": {"role": "user", "content": "<system-reminder>a reminder the CLI wrote</system-reminder>"}}),
        assistant(
            "2026-03-01T09:00:01.000Z",
            json!([{"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {"command": "cargo test parser"}}]),
        ),
        user(
            "2026-03-01T09:00:02.000Z",
            json!([{"type": "tool_result", "tool_use_id": "toolu_1", "content": "test result: FAILED"}]),
        ),
        json!({"type": "user", "isSidechain": true, "timestamp": "2026-03-01T09:00:03.000Z", "message": {"role": "user", "content": [{"type": "text", "text": "a subagent's prompt"}]}}),
        assistant("2026-03-01T09:00:04.000Z", json!([{"type": "text", "text": "The index is off by one."}])),
        said(
            "2026-03-01T09:00:05.000Z",
            "<command-name>/model</command-name>\n<command-message>model</command-message>\n<command-args>small</command-args>",
        ),
        said("2026-03-01T09:00:06.000Z", "[Request interrupted by user]"),
        said(
            "2026-03-01T09:00:07.000Z",
            "<cross-session-message from=\"acp/planner-1\" from-name=\"Planner\" hop=\"1\">\n\nPlease also cover the CRLF case.\n</cross-session-message>",
        ),
        said(
            "2026-03-01T09:00:08.000Z",
            "<cross-session-message from=\"droppen\" from-name=\"Droppen\" kind=\"status\" event=\"turn_end\" subject=\"acp/planner-1\" status=\"idle\">\n\n<status-receipt>\n<session ref=\"acp/planner-1\" name=\"Planner\"/>\n<state event=\"turn_end\" status=\"idle\" for=\"1m\"/>\n</status-receipt>\n</cross-session-message>",
        ),
        said("2026-03-01T09:00:09.000Z", "[Droppen] This session moved from account a to account b."),
        said(
            "2026-03-01T09:00:10.000Z",
            "<task-notification>\n<task-id>t-1</task-id>\n<status>completed</status>\n<summary>The build finished</summary>\n</task-notification>",
        ),
        json!({"type": "user", "isCompactSummary": true, "timestamp": "2026-03-01T09:00:11.000Z", "message": {"role": "user", "content": "This session is being continued from a previous conversation."}}),
        said("2026-03-01T09:00:12.000Z", "Thanks, ship it."),
        assistant("2026-03-01T09:00:13.000Z", json!([{"type": "text", "text": "Shipped."}])),
    ]
}

/// The list row for the session; `scope=all`, as the fixture is external.
async fn row(server: &TestServer) -> Value {
    let list = server.get_json("/api/sessions?scope=all").await;
    list["sessions"]
        .as_array()
        .expect("sessions")
        .iter()
        .find(|row| row["id"] == ID)
        .unwrap_or_else(|| panic!("no row for {ID} in {list}"))
        .clone()
}

#[tokio::test]
async fn a_sessions_inputs_are_the_ones_its_reader_typed_or_was_sent() {
    let server = TestServer::start_with(|home| {
        common::seed_transcript(&home.join(".claude"), "-workspace", ID, &entries());
    })
    .await;
    let unread = row(&server).await;
    assert_eq!(unread["unread"], true, "never looked at: {unread}");

    let listed = server.get_json(&format!("/api/sessions/claude/{ID}/inputs")).await;
    assert_eq!(listed["counts"], json!({"person": 2, "peer": 1}), "{listed}");
    assert_eq!(listed["origin"], "person");
    assert_eq!(listed["truncated"], false);
    let person = listed["inputs"].as_array().expect("inputs");
    let previews: Vec<&str> = person.iter().map(|input| input["preview"].as_str().expect("preview")).collect();
    assert_eq!(previews, ["Why does the parser panic on an empty line?", "Thanks, ship it."], "{listed}");
    assert_eq!(person[0]["more"], true, "its other block said something too");
    assert_eq!(person[0]["at"], "2026-03-01T09:00:00.000Z");

    let peers = server.get_json(&format!("/api/sessions/claude/{ID}/inputs?origin=peer&limit=10")).await;
    assert_eq!(peers["origin"], "peer");
    let peer = &peers["inputs"][0];
    assert_eq!(peers["inputs"].as_array().map(Vec::len), Some(1), "{peers}");
    assert_eq!(peer["preview"], "Please also cover the CRLF case.");
    assert_eq!(
        (peer["fromName"].as_str(), peer["fromRef"].as_str()),
        (Some("Planner"), Some("acp/planner-1"))
    );

    // Each index is the item the history route has there.
    let total = listed["totalItems"].as_u64().expect("totalItems");
    let page = server.get_json(&format!("/api/sessions/claude/{ID}/history?before={total}&from=0")).await;
    assert_eq!(page["startIndex"], 0, "{page}");
    let items = page["items"].as_array().expect("items");
    assert_eq!(items.len() as u64, total, "the whole transcript in one page");
    for input in person.iter().chain([peer]) {
        let item = &items[input["index"].as_u64().expect("index") as usize];
        assert_eq!((item["role"].as_str(), item["kind"].as_str()), (Some("user"), Some("text")), "{item}");
    }
    assert!(items[person[0]["index"].as_u64().expect("index") as usize]["text"]
        .as_str()
        .is_some_and(|text| text.starts_with("<ide_opened_file>")));
    assert_eq!(items[person[1]["index"].as_u64().expect("index") as usize]["text"], "Thanks, ship it.");
    assert!(items[peer["index"].as_u64().expect("index") as usize]["text"]
        .as_str()
        .is_some_and(|text| text.starts_with("<cross-session-message from=\"acp/planner-1\"")));

    // Paged back from the second input, only the first is left.
    let second = person[1]["index"].as_u64().expect("index");
    let older = server
        .get_json(&format!("/api/sessions/claude/{ID}/inputs?origin=person&before={second}&limit=1"))
        .await;
    assert_eq!(older["inputs"].as_array().map(Vec::len), Some(1), "{older}");
    assert_eq!(older["inputs"][0]["index"], person[0]["index"]);
    assert_eq!(older["truncated"], false);

    // Listing read nothing on the reader's behalf.
    let after = row(&server).await;
    assert_eq!(after["unread"], true, "still unread: {after}");
    assert_eq!(after["attentionAt"], unread["attentionAt"]);

    server.stop().await;
}

#[tokio::test]
async fn a_missing_session_or_an_unknown_origin_is_refused() {
    let server = TestServer::start_with(|home| {
        common::seed_transcript(&home.join(".claude"), "-workspace", ID, &entries());
    })
    .await;
    let (status, body) = server.get("/api/sessions/claude/66666666-6666-4666-8666-666666666666/inputs").await;
    assert_eq!(status, 404, "{body}");
    let (status, body) = server.get(&format!("/api/sessions/claude/{ID}/inputs?origin=robot")).await;
    assert_eq!(status, 400, "{body}");
    server.stop().await;
}
