use super::*;
use crate::record::{read_log, Recorders};
use crate::sessions::transcript::{subagent_dir, subagent_path};
use std::io::Write;

/// A session tree under a temporary home, as the CLI would leave it.
struct Session {
    home: tempfile::TempDir,
    paths: Arc<Paths>,
    dirs: droppen_instance::instance::InstanceDirs,
    transcript: PathBuf,
    id: String,
}

fn session(id: &str) -> Session {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Arc::new(Paths::new(home.path().to_path_buf()));
    let dirs = droppen_instance::instance::InstanceDirs::new(&paths.data_dir(), droppen_instance::instance::DEFAULT_INSTANCE).expect("valid name");
    dirs.create().expect("instance dirs");
    let project = crate::claude_roots::ClaudeRoots::of(&paths).managed_projects().join("-w-repo");
    std::fs::create_dir_all(&project).expect("project dir");
    let transcript = project.join(format!("{id}.jsonl"));
    std::fs::write(&transcript, b"").expect("transcript");
    Session {
        home,
        paths,
        dirs,
        transcript,
        id: id.to_string(),
    }
}

impl Session {
    fn append(&self, line: &str) {
        let mut file = std::fs::OpenOptions::new().append(true).open(&self.transcript).expect("open");
        writeln!(file, "{line}").expect("write");
    }

    fn log(&self) -> PathBuf {
        self.dirs.session_logs().join(format!("{}.ndjson", self.id))
    }

    fn cursor(&self) -> PathBuf {
        self.dirs.session_logs().join(format!("{}.offsets.json", self.id))
    }

    /// The cursor the file on disk currently holds for the transcript, read
    /// the way a restarted recorder would read it.
    fn saved_offset(&self) -> Option<u64> {
        let raw = std::fs::read(self.cursor()).ok()?;
        let cursors: Cursors = serde_json::from_slice(&raw).ok()?;
        let suffix = format!("{}.jsonl", self.id);
        cursors.lines.iter().find(|(key, _)| key.ends_with(&suffix)).map(|(_, offset)| *offset)
    }

    fn recorded(&self) -> Vec<Event> {
        read_log(&self.log()).unwrap_or_default().into_iter().map(|line| line.event).collect()
    }
}

async fn until(what: &str, mut check: impl FnMut() -> bool) {
    for _ in 0..600 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for {what}");
}

/// The whole point: what the CLI writes to disk lands in the recording,
/// subagents and their metas included, and a half-written line waits.
#[tokio::test]
async fn transcripts_subagents_and_metas_all_reach_the_recording() {
    let session = session("11111111-1111-4111-8111-111111111111");
    let recorders = Recorders::new_at(session.dirs.session_logs(), None, session.paths.clone());
    // Held for the whole test: dropping the handle is what stops the tailer.
    let _recorder = recorders.open(&session.id);

    session.append(r#"{"type":"user","n":1}"#);
    until("the first line", || {
        session
            .recorded()
            .iter()
            .any(|event| matches!(event, Event::Transcript { line, .. } if line.contains("\"n\":1")))
    })
    .await;

    // A subagent appearing mid-session is picked up without anything
    // telling the tailer it exists.
    let agent = subagent_path(&session.transcript, "abc123");
    std::fs::create_dir_all(agent.parent().expect("subagents dir")).expect("mkdir");
    std::fs::write(&agent, "{\"type\":\"assistant\",\"agent\":true}\n").expect("agent transcript");
    std::fs::write(
        agent.with_file_name("agent-abc123.meta.json"),
        br#"{"agentType":"Explore","toolUseId":"toolu_1"}"#,
    )
    .expect("agent meta");

    until("the subagent's transcript and meta", || {
        let events = session.recorded();
        events
            .iter()
            .any(|event| matches!(event, Event::Transcript { file, .. } if file == "agent:abc123"))
            && events
                .iter()
                .any(|event| matches!(event, Event::Sidecar { file, .. } if file == "agent-meta:abc123"))
    })
    .await;

    // The meta has no trailing newline, which is exactly why it is a
    // snapshot rather than a line stream.
    let events = session.recorded();
    let meta = events
        .iter()
        .find_map(|event| match event {
            Event::Sidecar { file, content, path, .. } if file == "agent-meta:abc123" => Some((content.clone(), path.clone())),
            _ => None,
        })
        .expect("the meta");
    assert!(meta.0.ends_with('}'), "a snapshot is the file, verbatim: {:?}", meta.0);
    assert!(
        meta.1.starts_with("projects/-w-repo/"),
        "paths are relative to the config root: {}",
        meta.1
    );

    // An agent a workflow filed one level down is followed too: the
    // recorder walks the directory exactly as the session page does.
    let nested = subagent_dir(&session.transcript).join("workflows").join("agent-wf1.jsonl");
    std::fs::create_dir_all(nested.parent().expect("workflows dir")).expect("mkdir");
    std::fs::write(&nested, "{\"type\":\"assistant\",\"workflow\":true}\n").expect("nested transcript");
    std::fs::write(nested.with_file_name("agent-wf1.meta.json"), br#"{"agentType":"Explore"}"#).expect("nested meta");
    until("the nested agent's transcript and meta", || {
        let events = session.recorded();
        events
            .iter()
            .any(|event| matches!(event, Event::Transcript { file, .. } if file == "agent:wf1"))
            && events
                .iter()
                .any(|event| matches!(event, Event::Sidecar { file, .. } if file == "agent-meta:wf1"))
    })
    .await;

    // A line the CLI has not finished writing is not recorded in half.
    let before = session.recorded().len();
    {
        let mut file = std::fs::OpenOptions::new().append(true).open(&session.transcript).expect("open");
        file.write_all(br#"{"type":"assistant","half":"#).expect("write");
    }
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(session.recorded().len(), before, "a half-written line waits for its newline");

    // …and arrives whole once it is finished.
    session.append(r#"true}"#);
    until("the completed line", || {
        session
            .recorded()
            .iter()
            .any(|event| matches!(event, Event::Transcript { line, .. } if line.contains("\"half\":true")))
    })
    .await;
    drop(session.home);
}

/// The reason the cursor file exists: a second recorder over the same
/// recording must not copy the transcript again — and must not skip what
/// was written after the first one let go either.
#[tokio::test]
async fn a_second_run_over_one_recording_does_not_repeat_the_transcript() {
    let session = session("22222222-2222-4222-8222-222222222222");
    let recorders = Recorders::new_at(session.dirs.session_logs(), None, session.paths.clone());

    let first = recorders.open(&session.id);
    session.append(r#"{"n":1}"#);
    until("the first run to record and checkpoint", || {
        session
            .recorded()
            .iter()
            .filter(|event| matches!(event, Event::Transcript { .. }))
            .count()
            == 1
            && session.saved_offset() == std::fs::metadata(&session.transcript).map(|meta| meta.len()).ok()
    })
    .await;
    drop(first);
    // The tailer stops with the last handle; give it the sweep it is owed.
    tokio::time::sleep(Duration::from_millis(200)).await;
    // Written while nothing is recording, so only the saved checkpoint can
    // tell the next run where to begin.
    session.append(r#"{"n":2}"#);

    let _second = recorders.open(&session.id);
    until("the second run to record", || {
        session
            .recorded()
            .iter()
            .filter(|event| matches!(event, Event::Transcript { .. }))
            .count()
            == 2
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let lines: Vec<String> = session
        .recorded()
        .into_iter()
        .filter_map(|event| match event {
            Event::Transcript { line, .. } => Some(line),
            _ => None,
        })
        .collect();
    assert_eq!(lines.len(), 2, "the second run carried on rather than starting again: {lines:?}");
    assert!(lines[0].contains("\"n\":1") && lines[1].contains("\"n\":2"), "{lines:?}");
    drop(session.home);
}

/// The reported bug: an idle session rewrote its cursor file once a second,
/// over and over, with byte-identical content. Once a recorder has caught
/// up there is nothing to persist, so an idle sweep must leave both the file
/// and its modification time alone.
#[tokio::test]
async fn idle_sweeps_leave_the_saved_cursor_untouched() {
    let session = session("55555555-5555-4555-8555-555555555555");
    let recorders = Recorders::new_at(session.dirs.session_logs(), None, session.paths.clone());
    let _recorder = recorders.open(&session.id);

    session.append(r#"{"n":1}"#);
    until("the line and its checkpoint", || {
        let len = std::fs::metadata(&session.transcript).map(|meta| meta.len()).ok();
        session
            .recorded()
            .iter()
            .any(|event| matches!(event, Event::Transcript { line, .. } if line.contains("\"n\":1")))
            && len.is_some()
            && session.saved_offset() == len
    })
    .await;
    // Let anything trailing the sweep that consumed the line settle; the
    // checkpoint write is the last thing it does.
    tokio::time::sleep(Duration::from_millis(300)).await;

    let before = std::fs::metadata(session.cursor()).expect("the cursor file").modified().expect("mtime");
    // Several polls with nothing to read.
    tokio::time::sleep(POLL * 3).await;
    let after = std::fs::metadata(session.cursor()).expect("the cursor file").modified().expect("mtime");
    assert_eq!(before, after, "idle sweeps rewrote an unchanged cursor file");
    drop(session.home);
}

/// A line the CLI appends moves the cursor, and the new position reaches
/// the file rather than only memory.
#[tokio::test]
async fn a_new_line_advances_and_persists_the_cursor() {
    let session = session("66666666-6666-4666-8666-666666666666");
    let recorders = Recorders::new_at(session.dirs.session_logs(), None, session.paths.clone());
    let _recorder = recorders.open(&session.id);

    session.append(r#"{"n":1}"#);
    session.append(r#"{"n":2}"#);
    let expected = std::fs::metadata(&session.transcript).expect("stat").len();
    until("the cursor to reach the end of the transcript", || {
        session.saved_offset() == Some(expected)
    })
    .await;

    let lines: Vec<String> = session
        .recorded()
        .into_iter()
        .filter_map(|event| match event {
            Event::Transcript { line, .. } => Some(line),
            _ => None,
        })
        .collect();
    assert_eq!(lines.len(), 2, "both lines are recorded: {lines:?}");
    assert_eq!(session.saved_offset(), Some(expected), "the advanced position is on disk");
    drop(session.home);
}

/// A transcript that shrinks is followed from the start again, and the
/// reset position is written down rather than only held in memory.
#[tokio::test]
async fn truncating_the_transcript_persists_the_reset() {
    let session = session("77777777-7777-4777-8777-777777777777");
    let recorders = Recorders::new_at(session.dirs.session_logs(), None, session.paths.clone());
    let _recorder = recorders.open(&session.id);

    session.append(r#"{"n":1}"#);
    let len = std::fs::metadata(&session.transcript).expect("stat").len();
    until("the first checkpoint", || session.saved_offset() == Some(len)).await;

    std::fs::write(&session.transcript, b"").expect("truncate");
    until("the reset checkpoint", || session.saved_offset() == Some(0)).await;

    assert!(
        session
            .recorded()
            .iter()
            .any(|event| matches!(event, Event::Note { text } if text.contains("shrank"))),
        "the truncation is announced"
    );
    assert_eq!(session.saved_offset(), Some(0), "the reset position is persisted");
    drop(session.home);
}

/// The budget's arithmetic, without any files.
#[test]
fn the_history_budget_is_spent_per_file_and_then_shared() {
    assert_eq!(budgeted_start(500, MAX_BACKFILL), 0, "a short file is taken whole");
    assert_eq!(
        budgeted_start(MAX_FILE_BACKFILL * 4, MAX_BACKFILL),
        MAX_FILE_BACKFILL * 3,
        "and a long one contributes only its last {MAX_FILE_BACKFILL} bytes"
    );
    // The shared pool binds before the per-file one when it is nearly gone:
    // the hundred-and-seventieth subagent of a session gets what is left,
    // which may be nothing at all.
    assert_eq!(budgeted_start(MAX_FILE_BACKFILL * 4, 1024), MAX_FILE_BACKFILL * 4 - 1024);
    assert_eq!(
        budgeted_start(MAX_FILE_BACKFILL * 4, 0),
        MAX_FILE_BACKFILL * 4,
        "an exhausted budget starts at the end"
    );
}

/// A recorder switched on over a session that already has a large
/// transcript takes a readable tail of it and leaves the rest on disk.
///
/// The measured failure this replaces: 228 MB copied in the first minute of
/// a recording whose ceiling is 256 MiB, for a session that then wrote
/// 0.1 MB a minute. The history was never lost — it is in the transcript
/// this very function reads — but the recording had spent its whole life
/// on it before witnessing a single turn.
#[tokio::test]
async fn a_fresh_recording_over_a_long_transcript_keeps_a_tail_and_says_what_it_left() {
    let session = session("44444444-4444-4444-8444-444444444444");
    // Comfortably past the per-file allowance, in lines big enough that the
    // cut lands inside one and the boundary logic has to do something.
    let filler = "x".repeat(64 * 1024);
    let lines = (MAX_FILE_BACKFILL / (64 * 1024) * 2) as usize;
    for n in 0..lines {
        session.append(&format!(r#"{{"n":{n},"pad":"{filler}"}}"#));
    }
    let recorders = Recorders::new_at(session.dirs.session_logs(), None, session.paths.clone());
    let _recorder = recorders.open(&session.id);

    until("the note about the history left behind", || {
        session
            .recorded()
            .iter()
            .any(|event| matches!(event, Event::Note { text } if text.contains("before them on disk")))
    })
    .await;
    // A line written after the recorder started must arrive whatever the
    // budget did to the history in front of it.
    session.append(r#"{"n":"live"}"#);
    until("the line after the cut", || {
        session
            .recorded()
            .iter()
            .any(|event| matches!(event, Event::Transcript { line, .. } if line.contains("\"live\"")))
    })
    .await;

    let events = session.recorded();
    let recorded: Vec<String> = events
        .iter()
        .filter_map(|event| match event {
            Event::Transcript { line, .. } => Some(line.clone()),
            _ => None,
        })
        .collect();
    let copied: usize = recorded.iter().map(|line| line.len() + 1).sum();
    assert!(
        copied <= MAX_FILE_BACKFILL as usize + 64 * 1024 + 64,
        "the tail is bounded by the allowance plus the line the cut fell inside: {copied}"
    );
    assert!(
        recorded.iter().all(|line| serde_json::from_str::<serde_json::Value>(line).is_ok()),
        "the cut moved forward to a line boundary, so nothing was recorded in half"
    );
    assert!(
        !recorded.iter().any(|line| line.starts_with(r#"{"n":0,"#)),
        "the oldest history was left on disk"
    );
    assert!(
        recorded.iter().any(|line| line.starts_with(&format!(r#"{{"n":{},"#, lines - 1))),
        "and the newest history came along, so the recording opens mid-conversation rather than mid-sentence"
    );
    drop(session.home);
}

/// A recording with history and no cursors cannot know what was recorded,
/// so it says so rather than duplicating.
#[tokio::test]
async fn a_lost_cursor_file_costs_a_note_rather_than_a_duplicate() {
    let session = session("33333333-3333-4333-8333-333333333333");
    let recorders = Recorders::new_at(session.dirs.session_logs(), None, session.paths.clone());
    session.append(r#"{"already":"there"}"#);
    // A recording that exists, with no cursors beside it.
    std::fs::create_dir_all(session.dirs.session_logs()).expect("dir");
    std::fs::write(
        session.log(),
        b"{\"v\":1,\"at\":\"2026-01-01T00:00:00.000Z\",\"kind\":\"note\",\"text\":\"an earlier run\"}\n",
    )
    .expect("seed");

    let _recorder = recorders.open(&session.id);
    // The gap is announced by the first sweep, and only what the CLI writes
    // *after* that sweep can be recorded — so the test waits for it rather
    // than racing it.
    until("the gap to be announced", || {
        session
            .recorded()
            .iter()
            .any(|event| matches!(event, Event::Note { text } if text.contains("were not recorded")))
    })
    .await;
    session.append(r#"{"after":"the gap"}"#);
    until("the line after the gap", || {
        session
            .recorded()
            .iter()
            .any(|event| matches!(event, Event::Transcript { line, .. } if line.contains("the gap")))
    })
    .await;

    let events = session.recorded();
    assert!(
        events
            .iter()
            .any(|event| matches!(event, Event::Note { text } if text.contains("were not recorded"))),
        "the gap is announced: {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::Transcript { line, .. } if line.contains("already"))),
        "and the history that could not be placed is not recorded twice"
    );
    drop(session.home);
}

/// The issue's own metric, as a harness rather than a pass/fail test: how
/// many modification-time changes the cursor files take while their
/// sessions sit idle. Run before and after a change with
/// `--run-ignored ignored`, and report the pair.
///
/// The reproduction was 31 cursor files over an eight-second idle window on
/// one desktop server: 252 modification-time changes, with the content hash
/// identical before and after every one. The initial checkpoint each file
/// takes when the recorder first meets it is excluded by the warm-up; the
/// steady state this measures is the bug.
#[tokio::test]
#[ignore = "measurement harness: run with --run-ignored ignored"]
async fn measure_idle_cursor_writes() {
    const SESSIONS: usize = 31;
    const WINDOW: Duration = Duration::from_secs(8);

    let sessions: Vec<Session> = (0..SESSIONS).map(|n| session(&format!("{n:08x}-0000-4000-8000-{n:012x}"))).collect();
    let mut held = Vec::new();
    for session in &sessions {
        let recorders = Recorders::new_at(session.dirs.session_logs(), None, session.paths.clone());
        held.push(recorders.open(&session.id));
    }
    // The first sweep writes every initial checkpoint. Only what happens
    // after it settles is the idle cost.
    until("every initial checkpoint", || sessions.iter().all(|session| session.cursor().exists())).await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    let stamp = |session: &Session| std::fs::metadata(session.cursor()).ok().and_then(|meta| meta.modified().ok());
    let mut last: Vec<_> = sessions.iter().map(stamp).collect();
    let mut changes = 0usize;
    let end = std::time::Instant::now() + WINDOW;
    while std::time::Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(10)).await;
        for (index, session) in sessions.iter().enumerate() {
            let now = stamp(session);
            if now != last[index] {
                changes += 1;
                last[index] = now;
            }
        }
    }
    println!(
        "MEASURE idle cursor writes: {changes} modification-time changes across {SESSIONS} sessions in {}s",
        WINDOW.as_secs()
    );
    assert_eq!(changes, 0, "an idle sweep had nothing to persist");
    drop(held);
    drop(sessions);
}
