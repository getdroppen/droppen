//! [`super::read_latest_header`]: the native id a session reopens with is the
//! newest `session_switch`'s, however much the session said after it.

use std::io::Write;
use std::path::Path;

use super::read_latest_header;

const HEADER: &str =
    r#"{"type":"session","id":"s1","agent":"agy","agentSessionId":"native-first","cwd":"/tmp/work","timestamp":"2026-01-01T00:00:00Z"}"#;

fn switch(id: &str) -> String {
    format!(r#"{{"agentSessionId":"{id}","accountId":"acct-b","type":"session_switch","timestamp":"2026-01-01T00:00:01Z"}}"#)
}

/// About `bytes` of ordinary records, a few hundred bytes a line.
fn chatter(bytes: usize) -> String {
    let line = format!(
        r#"{{"type":"assistant","text":"{}","timestamp":"2026-01-01T00:00:02Z"}}"#,
        "x".repeat(400)
    );
    let mut out = String::with_capacity(bytes + line.len());
    while out.len() < bytes {
        out.push_str(&line);
        out.push('\n');
    }
    out
}

fn append(path: &Path, text: &str) {
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path).expect("open");
    file.write_all(text.as_bytes()).expect("append");
}

async fn latest(path: &Path) -> Option<String> {
    read_latest_header(path).await.expect("a header").agent_session_id
}

/// A switch a megabyte and more from the end is still the one the session
/// reopens with: not the header's id it was switched away from.
#[tokio::test]
async fn a_switch_far_from_the_end_is_still_the_latest() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("far.jsonl");
    append(&path, &format!("{HEADER}\n{}\n", switch("native-switched")));
    append(&path, &chatter(1_200_000));
    assert!(std::fs::metadata(&path).expect("size").len() > 1_200_000);

    assert_eq!(latest(&path).await.as_deref(), Some("native-switched"));
    let header = read_latest_header(&path).await.expect("a header");
    assert_eq!(header.cwd.as_deref(), Some("/tmp/work"), "the working directory is the header's");
}

/// Of several switches, the newest; with none, the header's id.
#[tokio::test]
async fn the_newest_of_several_switches_and_the_header_without_one() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("many.jsonl");
    append(&path, &format!("{HEADER}\n{}\n", switch("native-two")));
    append(&path, &chatter(300_000));
    append(&path, &format!("{}\n", switch("native-three")));
    append(&path, &chatter(700_000));
    assert_eq!(latest(&path).await.as_deref(), Some("native-three"));

    let none = dir.path().join("none.jsonl");
    append(&none, &format!("{HEADER}\n"));
    append(&none, &chatter(500_000));
    assert_eq!(latest(&none).await.as_deref(), Some("native-first"));

    // A record that only mentions the word, or names an id that cannot be
    // one, switches nothing.
    let odd = dir.path().join("odd.jsonl");
    append(&odd, &format!("{HEADER}\n{}\n", switch("native-good")));
    append(
        &odd,
        "{\"type\":\"assistant\",\"text\":\"\\\"session_switch\\\" is a record type\",\"timestamp\":\"2026-01-01T00:00:03Z\"}\n",
    );
    append(&odd, &format!("{}\n", switch("../escape")));
    assert_eq!(latest(&odd).await.as_deref(), Some("native-good"));
}

/// What was read is remembered, and what is appended after it is read on its
/// own: a later switch is seen, a later turn keeps the one before, and a file
/// that got shorter is read again from its end.
#[tokio::test]
async fn appends_after_a_read_are_read_on_their_own() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("grows.jsonl");
    append(&path, &format!("{HEADER}\n"));
    append(&path, &chatter(200_000));
    assert_eq!(latest(&path).await.as_deref(), Some("native-first"));

    append(&path, &format!("{}\n", switch("native-later")));
    assert_eq!(latest(&path).await.as_deref(), Some("native-later"), "a switch appended since");
    append(&path, &chatter(300_000));
    assert_eq!(latest(&path).await.as_deref(), Some("native-later"), "turns appended since");

    // A switch written in two halves, the read in between.
    let half = switch("native-halves");
    let (first, second) = half.split_at(half.len() / 2);
    append(&path, first);
    assert_eq!(latest(&path).await.as_deref(), Some("native-later"), "half a line is no record");
    append(&path, &format!("{second}\n"));
    assert_eq!(latest(&path).await.as_deref(), Some("native-halves"), "the line finished");

    std::fs::write(&path, format!("{HEADER}\n{}\n", switch("native-rewritten"))).expect("rewrite");
    assert_eq!(latest(&path).await.as_deref(), Some("native-rewritten"), "a shorter file is read anew");
}
