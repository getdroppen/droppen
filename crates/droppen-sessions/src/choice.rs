//! What a session last ran with, read back out of its transcript however far
//! back that was written ([`CliChoice::read_back`]).

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use serde_json::{Map, Value};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use crate::util::{try_parse, BackwardLines, BoundedMap, LossyLines};
use crate::{compressed, CliChoice};
use droppen_base::time::mtime_ms;
use droppen_http::openapi_ext::Nullable;

/// How many transcripts' readings are remembered.
const READINGS_MAX: usize = 1024;
/// The most a first reading of a plain transcript reads back.
const SCAN_BUDGET: u64 = 256 * 1024 * 1024;
/// How much a search for a transcript's last whole line reads first: one that
/// ends in a newline, as a transcript between writes does, needs no more.
const LINE_END_FIRST: u64 = 4 * 1024;
/// The most it reads at a time once that was not enough.
const LINE_END_MAX: u64 = 1024 * 1024;

/// A model/effort pair as an entry names it, with the entry's timestamp.
type Pair = (Option<String>, Option<String>, Option<String>);

/// A transcript's choice as it was last read, and how far the reading went.
#[derive(Clone)]
struct Reading {
    /// The file's length when it was read.
    len: u64,
    /// Its modification time then: a compressed file is read whole, and only
    /// again once it changed.
    mtime: f64,
    /// Where the last whole line read ended: a plain file is only ever
    /// appended to, so the next reading reads from here.
    line_end: u64,
    /// The newest pair an entry named.
    pair: Option<Pair>,
    /// The newest settled permission reading (see [`CliChoice::read_back`]).
    permission: Option<Option<String>>,
}

/// Each transcript's last reading, by the file it was read from.
static READINGS: LazyLock<BoundedMap<PathBuf, Reading>> = LazyLock::new(|| BoundedMap::new(READINGS_MAX));

/// What reads one entry: its pair, or `None` when it names none.
type Extract<'a> = &'a (dyn Fn(&Map<String, Value>) -> Option<(Option<String>, Option<String>)> + Sync);
/// What reads one entry's permission reading (see [`CliChoice::read_back`]).
type PermissionOf<'a> = &'a (dyn Fn(&Map<String, Value>) -> Option<Option<String>> + Sync);

impl CliChoice {
    /// The newest model/effort pair and permission mode a transcript names,
    /// however far back that was written.
    ///
    /// Both CLIs record the pair once per turn — Claude on every assistant
    /// entry, Codex in the `turn_context` that opens one — so the newest entry
    /// that names either is what the session is set to run. `extract` reads one
    /// entry and returns its pair, or `None` when the entry says nothing about
    /// them.
    ///
    /// `permission_of` returns `None` for an entry that says nothing about the
    /// mode, `Some(None)` for the newest entry that would carry it but did not,
    /// and `Some(Some(mode))` for a reading. The newest settled answer counts,
    /// so a transcript from a CLI that recorded the mode only on its first turn
    /// cannot contribute a stale — possibly broader — mode.
    ///
    /// A fixed tail is not enough: one tool result, or a turn's worth of
    /// output, can push the entry out of it, and the composer then falls back
    /// to a default the next message would switch the session to. So a plain
    /// transcript is read back from its end until both are found, once; it is
    /// only ever appended to, so each later reading reads only what was
    /// appended since — from the end of the last whole line it read, to the
    /// length it measured — and a newer entry there replaces the one known. A
    /// compressed one is cold (its CLI decompresses it before it next writes),
    /// and a zstd frame can only be read from its start: it is read through
    /// once, and again only once it changed.
    ///
    /// Only lines that contain one of `mentions` are parsed: a transcript is
    /// mostly entries neither reader wants.
    pub async fn read_back(
        path: &Path,
        mentions: &[&str],
        extract: impl Fn(&Map<String, Value>) -> Option<(Option<String>, Option<String>)> + Sync,
        permission_of: impl Fn(&Map<String, Value>) -> Option<Option<String>> + Sync,
    ) -> Option<Self> {
        let (found, metadata) = compressed::locate(path).await.ok()?;
        let (len, mtime) = (metadata.len(), mtime_ms(&metadata));
        let known = READINGS.get(&found);
        let reading = if compressed::is_compressed(&found) {
            match known.filter(|reading| reading.len == len && reading.mtime == mtime) {
                Some(reading) => reading,
                None => read_through(path, len, mtime, mentions, &extract, &permission_of).await?,
            }
        } else {
            match known.filter(|reading| reading.len <= len && reading.line_end <= len) {
                Some(reading) if reading.len == len => reading,
                Some(reading) => read_appended(&found, len, mtime, reading, mentions, &extract, &permission_of).await?,
                None => read_appended(&found, len, mtime, Reading::empty(), mentions, &extract, &permission_of).await?,
            }
        };
        READINGS.insert(found, reading.clone());
        reading.choice()
    }
}

impl Reading {
    /// Nothing read yet.
    fn empty() -> Self {
        Self {
            len: 0,
            mtime: 0.0,
            line_end: 0,
            pair: None,
            permission: None,
        }
    }

    /// The choice it holds, when it holds one.
    fn choice(&self) -> Option<CliChoice> {
        let (model, effort, at) = self.pair.clone().unwrap_or((None, None, None));
        let permission = self.permission.clone().flatten();
        (model.is_some() || effort.is_some() || permission.is_some()).then(|| CliChoice {
            model: Nullable(model),
            effort: Nullable(effort),
            permission: Nullable(permission),
            at: Nullable(at),
        })
    }
}

/// What a line says, when it says something either reader wants.
fn read_line(line: &str, mentions: &[&str], extract: Extract<'_>, permission_of: PermissionOf<'_>) -> (Option<Pair>, Option<Option<String>>) {
    if !mentions.iter().any(|mention| line.contains(mention)) {
        return (None, None);
    }
    let Some(entry) = try_parse(line) else { return (None, None) };
    let pair = extract(&entry).map(|(model, effort)| (model, effort, entry.get("timestamp").and_then(Value::as_str).map(str::to_owned)));
    (pair, permission_of(&entry))
}

/// `known`, with what a plain transcript's first `len` bytes say after it: read
/// back from `len` to where `known` ended, newest first, until both are found.
/// With nothing known, back from `len` as far as [`SCAN_BUDGET`] goes.
async fn read_appended(
    found: &Path,
    len: u64,
    mtime: f64,
    known: Reading,
    mentions: &[&str],
    extract: Extract<'_>,
    permission_of: PermissionOf<'_>,
) -> Option<Reading> {
    // From the newline that ends the last whole line read: the line after it
    // is then read whole, rather than held back as one cut short.
    let budget = match known.line_end {
        0 if known.len == 0 => SCAN_BUDGET,
        0 => len,
        end => len - (end - 1),
    };
    let mut lines = BackwardLines::open_until(found, len, budget).await.ok()?;
    let (mut pair, mut permission) = (None, None);
    while pair.is_none() || permission.is_none() {
        let Ok(Some(line)) = lines.next_line().await else { break };
        let (said, mode) = read_line(&line, mentions, extract, permission_of);
        if pair.is_none() {
            pair = said;
        }
        if permission.is_none() {
            permission = mode;
        }
    }
    Some(Reading {
        len,
        mtime,
        line_end: line_end(found, len).await.ok()?,
        pair: pair.or(known.pair),
        permission: permission.or(known.permission),
    })
}

/// What a compressed transcript says, read through to its end.
async fn read_through(
    path: &Path,
    len: u64,
    mtime: f64,
    mentions: &[&str],
    extract: Extract<'_>,
    permission_of: PermissionOf<'_>,
) -> Option<Reading> {
    let mut lines = LossyLines::open(path).await.ok()?;
    let (mut pair, mut permission) = (None, None);
    while let Ok(Some(line)) = lines.next_line().await {
        let (said, mode) = read_line(&line, mentions, extract, permission_of);
        pair = said.or(pair);
        permission = mode.or(permission);
    }
    Some(Reading {
        len,
        mtime,
        line_end: len,
        pair,
        permission,
    })
}

/// Where the last whole line of `path`'s first `len` bytes ends: just past
/// its last newline, or 0 when it has none.
async fn line_end(path: &Path, len: u64) -> std::io::Result<u64> {
    let mut file = tokio::fs::File::open(path).await?;
    let mut end = len;
    let mut step = LINE_END_FIRST;
    while end > 0 {
        let start = end.saturating_sub(step);
        step = (step * 2).min(LINE_END_MAX);
        let mut chunk = vec![0; usize::try_from(end - start).unwrap_or(usize::MAX)];
        file.seek(std::io::SeekFrom::Start(start)).await?;
        file.read_exact(&mut chunk).await?;
        if let Some(at) = chunk.iter().rposition(|byte| *byte == b'\n') {
            return Ok(start + at as u64 + 1);
        }
        end = start;
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// What Claude's transcripts say, as its reader reads them: the model and
    /// effort on an assistant entry, the mode on a user one.
    async fn choice_of(path: &Path) -> Option<CliChoice> {
        CliChoice::read_back(
            path,
            &["\"type\":\"assistant\"", "\"type\":\"user\""],
            |entry| {
                (entry.get("type").and_then(Value::as_str) == Some("assistant")).then(|| {
                    (
                        entry.get("message").and_then(|message| message.get("model")).and_then(Value::as_str).map(str::to_owned),
                        entry.get("effort").and_then(Value::as_str).map(str::to_owned),
                    )
                })
            },
            |entry| {
                (entry.get("type").and_then(Value::as_str) == Some("user"))
                    .then(|| entry.get("permissionMode").and_then(Value::as_str).map(str::to_owned))
            },
        )
        .await
    }

    fn assistant(model: &str) -> String {
        format!(r#"{{"type":"assistant","timestamp":"t","message":{{"model":"{model}","content":[]}},"effort":"high"}}"#)
    }

    fn user(mode: &str) -> String {
        format!(r#"{{"type":"user","timestamp":"t","permissionMode":"{mode}","message":{{"content":[{{"type":"text","text":"go"}}]}}}}"#)
    }

    /// A tool result's worth of text: what the reader is not after.
    fn noise(bytes: usize) -> String {
        format!(r#"{{"type":"progress","data":"{}"}}"#, "x".repeat(bytes))
    }

    fn append(path: &Path, lines: &[String]) {
        let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path).expect("open");
        for line in lines {
            writeln!(file, "{line}").expect("write");
        }
    }

    fn model(choice: Option<CliChoice>) -> Option<String> {
        choice.and_then(|choice| choice.model.0)
    }

    /// Found however far back, kept as the file grows, replaced by a newer one,
    /// and read again for a file shorter than it was.
    #[tokio::test]
    async fn the_choice_is_found_however_far_back_and_kept_as_the_file_grows() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("long.jsonl");
        append(&path, &[user("plan"), assistant("m:first"), noise(3 * 1024 * 1024)]);
        let choice = choice_of(&path).await.expect("a choice");
        assert_eq!((choice.model.0.as_deref(), choice.permission.0.as_deref()), (Some("m:first"), Some("plan")));

        append(&path, &[noise(2 * 1024 * 1024)]);
        assert_eq!(model(choice_of(&path).await).as_deref(), Some("m:first"), "still there as it grows");
        append(&path, &[user("auto"), assistant("m:second"), noise(512 * 1024)]);
        let choice = choice_of(&path).await.expect("a choice");
        assert_eq!((choice.model.0.as_deref(), choice.permission.0.as_deref()), (Some("m:second"), Some("auto")), "the newer one wins");

        std::fs::write(&path, format!("{}\n", noise(10))).expect("rewrite");
        assert!(choice_of(&path).await.is_none(), "a shorter file is not the same transcript");
    }

    /// A reading reads what it measured, from where the last one ended: what
    /// is appended meanwhile cannot move it past an entry written in between.
    #[tokio::test]
    async fn an_entry_is_not_skipped_by_what_was_appended_while_it_was_read() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("racing.jsonl");
        append(&path, &[assistant("m:first")]);
        assert_eq!(model(choice_of(&path).await).as_deref(), Some("m:first"));
        let known = READINGS.get(&path).expect("remembered");

        append(&path, &[assistant("m:second")]);
        let measured = std::fs::metadata(&path).expect("stat").len();
        append(&path, &[noise(512 * 1024)]);
        let reading = read_appended(&path, measured, 0.0, known, &["\"type\":\"assistant\""], &|entry: &Map<String, Value>| {
            entry.get("message").and_then(|message| message.get("model")).and_then(Value::as_str).map(|model| (Some(model.to_owned()), None))
        }, &|_: &Map<String, Value>| None)
        .await
        .expect("a reading");
        assert_eq!(reading.pair.and_then(|pair| pair.0).as_deref(), Some("m:second"));
        assert_eq!(reading.len, measured);
    }

    /// An entry read half-written is read whole the next time, however long:
    /// the next reading starts where the last whole line ended.
    #[tokio::test]
    async fn an_entry_read_half_written_is_found_once_whole() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("half.jsonl");
        append(&path, &[assistant("m:first")]);
        assert_eq!(model(choice_of(&path).await).as_deref(), Some("m:first"));
        // A long assistant entry, cut a long way into it.
        let long = format!(r#"{{"type":"assistant","timestamp":"t","message":{{"model":"m:long","content":[{{"type":"text","text":"{}"}}]}}}}"#, "y".repeat(256 * 1024));
        let (head, tail) = long.split_at(long.len() - 10);
        std::fs::OpenOptions::new().append(true).open(&path).expect("open").write_all(head.as_bytes()).expect("write");
        assert_eq!(model(choice_of(&path).await).as_deref(), Some("m:first"), "nothing whole to read yet");
        append(&path, &[tail.to_owned()]);
        assert_eq!(model(choice_of(&path).await).as_deref(), Some("m:long"));
    }

    /// A compressed transcript is read through, and its newest entries count.
    #[tokio::test]
    async fn a_compressed_transcript_is_read_through() {
        let dir = tempfile::tempdir().expect("tempdir");
        let plain = dir.path().join("rollout.jsonl");
        let text = [user("plan"), assistant("m:old"), noise(2 * 1024 * 1024), user("auto"), assistant("m:new"), noise(1024)].join("\n") + "\n";
        std::fs::write(compressed::compressed_path(&plain), compressed::compress(text.as_bytes())).expect("compressed");
        let choice = choice_of(&plain).await.expect("a choice");
        assert_eq!((choice.model.0.as_deref(), choice.permission.0.as_deref()), (Some("m:new"), Some("auto")));
    }

    /// A rollout decompressed back to plain, as Codex does before it writes
    /// again, reads as it did, and then as it grows.
    #[tokio::test]
    async fn a_transcript_decompressed_back_to_plain_reads_as_before() {
        let dir = tempfile::tempdir().expect("tempdir");
        let plain = dir.path().join("rollout.jsonl");
        let text = [assistant("m:old"), noise(1024 * 1024)].join("\n") + "\n";
        let packed = compressed::compressed_path(&plain);
        std::fs::write(&packed, compressed::compress(text.as_bytes())).expect("compressed");
        assert_eq!(model(choice_of(&plain).await).as_deref(), Some("m:old"));
        std::fs::write(&plain, &text).expect("plain");
        std::fs::remove_file(&packed).expect("decompressed");
        assert_eq!(model(choice_of(&plain).await).as_deref(), Some("m:old"));
        append(&plain, &[assistant("m:new")]);
        assert_eq!(model(choice_of(&plain).await).as_deref(), Some("m:new"));
    }

    /// The newest user turn settles the mode even when it records none, across
    /// readings too: a mode it does not name is not one the session runs.
    #[tokio::test]
    async fn a_newer_turn_without_a_mode_settles_it_across_readings() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("modes.jsonl");
        append(&path, &[user("bypassPermissions"), assistant("m:first")]);
        assert_eq!(choice_of(&path).await.and_then(|choice| choice.permission.0).as_deref(), Some("bypassPermissions"));
        append(&path, &[r#"{"type":"user","timestamp":"t","message":{"content":[{"type":"text","text":"again"}]}}"#.to_owned()]);
        let choice = choice_of(&path).await.expect("a choice");
        assert_eq!((choice.permission.0, choice.model.0.as_deref()), (None, Some("m:first")));
    }

    /// Only a line that mentions what the reader is after is parsed.
    #[tokio::test]
    async fn a_line_mentioning_nothing_wanted_is_not_read() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("unmentioned.jsonl");
        append(&path, &[r#"{"kind":"assistant","message":{"model":"m:unseen"}}"#.to_owned()]);
        let seen = CliChoice::read_back(&path, &["\"type\":\"assistant\""], |_| Some((Some("m:any".into()), None)), |_| None).await;
        assert!(seen.is_none());
    }
}
