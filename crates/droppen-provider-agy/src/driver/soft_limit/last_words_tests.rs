//! A turn's last words: what it said after its last tool call, and after the
//! agent's last usage update too, so a banner that came after the model's own
//! reply is still read on its own.

use droppen_acp::protocol::SessionUpdate;
use serde_json::json;

use super::{LastWords, KEPT_BYTES};

/// The banner as agy once sent it, one update, after the model had replied
/// and agy had read out the context's usage.
const BANNER: &str = "\n⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 110h8m8s.\n";

fn update(update: serde_json::Value) -> SessionUpdate {
    serde_json::from_value(update).expect("a session update")
}

fn text(text: &str) -> SessionUpdate {
    update(json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}}))
}

fn usage() -> SessionUpdate {
    update(json!({"sessionUpdate": "usage_update", "used": 52_000, "size": 1_000_000}))
}

fn tool_done() -> SessionUpdate {
    update(json!({"sessionUpdate": "tool_call_update", "toolCallId": "tc-1", "status": "completed"}))
}

fn said(updates: &[SessionUpdate]) -> Vec<String> {
    let mut words = LastWords::default();
    for update in updates {
        words.note(update);
    }
    words.texts().map(str::to_string).collect()
}

#[test]
fn a_reply_after_a_usage_update_is_read_on_its_own_too() {
    let reply = "The parser reads both forms now.\n";
    assert_eq!(
        said(&[tool_done(), text(reply), usage(), text(BANNER)]),
        [format!("{reply}{BANNER}"), BANNER.to_string()],
        "all of it, then the last reply alone"
    );
    assert_eq!(
        said(&[tool_done(), text(BANNER)]),
        [BANNER, BANNER],
        "with no usage between, the last reply is all of it"
    );
    assert_eq!(
        said(&[text(BANNER), usage()]),
        [BANNER, ""],
        "a usage update after the banner leaves all of it whole"
    );
}

#[test]
fn a_long_reply_before_the_usage_update_leaves_the_last_one() {
    let long = "x".repeat(KEPT_BYTES);
    assert_eq!(
        said(&[text(&long), text("and more"), usage(), text(BANNER)]),
        [BANNER],
        "too long to be a banner whole, the last reply still can be"
    );
    assert_eq!(
        said(&[text(&long), text("and more"), tool_done(), text(BANNER)]),
        [BANNER, BANNER],
        "a tool call starts both afresh"
    );
    assert_eq!(
        said(&[text(&long), usage(), text("and more")]),
        ["and more"],
        "past the bound, all of it is no banner"
    );
}
