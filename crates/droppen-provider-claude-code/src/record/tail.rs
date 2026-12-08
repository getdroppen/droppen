//! Copying a session's transcript files into its recording as they grow.
//!
//! The stream-json a resident writes is what the *driver* reads; it is not what
//! the Session page renders. That comes off disk — `<project>/<id>.jsonl`, the
//! `subagents/agent-*.jsonl` of every child agent, the `.meta.json` beside each
//! one that links an agent back to the `Task` call that spawned it, and the
//! `tasks/<id>/*.json` checklist. A recording that held only stdio would replay
//! into a Session page with no transcript, no drill-down and no checklist,
//! which is to say into nothing worth looking at.
//!
//! So this task follows those files for as long as a resident is alive, and
//! writes what they gained into the recording. Two shapes, because the CLI
//! writes two:
//!
//! * **Append-only line streams** — the `.jsonl` transcripts. Followed by byte
//!   offset, one [`Event::Transcript`] per complete line. A line without its
//!   terminating newline is the CLI caught mid-write, and is left for the next
//!   sweep rather than recorded in half.
//! * **Rewritten snapshots** — the agent metas (a single line with *no*
//!   trailing newline, so a line-follower would never see them) and the
//!   checklist files, which the CLI rewrites in place as a task's status
//!   changes. Recorded whole, as [`Event::Sidecar`], whenever they change.
//!
//! # Why there is a cursor file
//!
//! A recording is appended to across runs and across servers: the same session
//! is driven by a fresh resident after every settings change, and by a fresh
//! *server* after every upgrade. Each of those opens the recording again, and
//! each would copy the whole transcript from byte zero — a recording holding
//! four copies of a conversation replays into a transcript holding four copies
//! of a conversation. `<session-id>.offsets.json` beside the recording is what
//! remembers how far the last one got.
//!
//! When it is missing but the recording is not — a recorder switched on
//! mid-session, a cursor file somebody deleted — the transcript is picked up at
//! its *end* and a [`Event::Note`] says so. Recording a duplicate would be
//! silently wrong; recording a gap is loudly incomplete, which is the failure a
//! person can act on.
//!
//! # Why history is rationed
//!
//! A *fresh* recording over a session that already exists is the other side of
//! the same question, and it has a different answer: the history is real, and
//! it is right there in the file being read. Copying all of it is what fills a
//! recording's ceiling before it has witnessed anything — see [`MAX_BACKFILL`]
//! for the measurement — so each file this tailer meets for the first time
//! contributes a bounded tail of what it already held, and says in a
//! [`Event::Note`] how much it left behind. `replay` needs no more than that:
//! the bytes it skipped are still on disk, in the transcript they came from.
//!
//! # Timing
//!
//! `notify` plus a poll, exactly as [`droppen_base::watch`] does it and for the
//! same reason: the watcher is an optimisation (it makes a recording's
//! timestamps match the moment the CLI wrote, which is what replay's pacing
//! reads), and the poll is the correctness backstop for every filesystem and
//! sandbox where the watcher says nothing.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::mpsc;

use super::{Event, Line, Stop, SCHEMA};
use droppen_base::watch::{self, FileEvents};
use droppen_instance::paths::{ClaudeRoot, Paths};
use crate::sessions::transcript::{SubagentFileKind, SubagentFilesExt};
use droppen_base::time::{iso8601, mtime_ms};

/// How often the files are looked at when the watcher says nothing.
const POLL: Duration = Duration::from_secs(1);

/// The window a burst of writes is coalesced into, matching the feed's.
const DEBOUNCE: Duration = Duration::from_millis(150);

/// The most any one file may contribute to a single sweep.
///
/// A recording that opens on a session with a hundred megabytes of history
/// would otherwise read all of it into memory in one go. Reaching this cap does
/// not delay anything: the sweep loop goes straight round again.
const MAX_CHUNK: u64 = 8 * 1024 * 1024;

/// How much of a file's *existing* content a recording will take on.
///
/// See [`State::start_of`]. Per file, so that the main transcript cannot spend
/// the whole allowance and leave a session's subagents — which is what the
/// drill-down renders — with nothing.
const MAX_FILE_BACKFILL: u64 = 1024 * 1024;

/// How much existing content a whole recording will take on, across every file.
///
/// The number that stops a long-lived session from filling its ceiling in one
/// sweep. The case it is measured against is real: switching recording on over
/// a session with a hundred and seventy subagent transcripts copied **228 MB in
/// the first minute** and then averaged 0.1 MB a minute for the next forty —
/// that is, 99% of a 256 MiB budget spent on history before the recording had
/// witnessed anything at all.
const MAX_BACKFILL: u64 = 16 * 1024 * 1024;

/// Where to start reading a file this recording has never seen.
///
/// Split out from [`State::start_of`] because it is the whole of the policy and
/// none of the I/O: everything else there is opening files and finding line
/// boundaries. `0` means the file is short enough to take whole.
fn budgeted_start(len: u64, remaining: u64) -> u64 {
    len.saturating_sub(remaining.min(MAX_FILE_BACKFILL))
}

/// What the tailer is started with.
pub(super) struct Tail {
    /// The recording's writer.
    pub tx: mpsc::UnboundedSender<Line>,
    /// Where transcripts are discovered.
    pub paths: Arc<Paths>,
    /// The session id to follow, which `adopt` moves under us.
    pub follow: Arc<Mutex<String>>,
    /// Raised when the last [`super::Recorder`] handle goes.
    pub stop: Arc<Stop>,
    /// Where the cursors are kept between runs.
    pub offsets: PathBuf,
    /// Whether the recording was empty when it was opened — that is, whether
    /// there is any history worth catching up on.
    pub fresh: bool,
}

/// How far each file has been recorded.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Cursors {
    /// Byte offsets into the append-only transcripts, keyed by `<root>/<path>`.
    #[serde(default)]
    lines: HashMap<String, u64>,
    /// `<len>:<mtime-ms>` of each snapshot file, keyed the same way.
    ///
    /// A fingerprint rather than a hash, so a sweep costs one `stat` per
    /// sidecar instead of a read: the CLI rewrites these files at distinct
    /// moments, and two rewrites in the same millisecond that also leave the
    /// file exactly as long is not a case worth a per-sweep read of every task
    /// file in the session.
    #[serde(default)]
    snapshots: HashMap<String, String>,
}

/// Follow a session's files until the recorder is dropped.
pub(super) async fn run(tail: Tail) {
    let mut state = State {
        cursors: load(&tail.offsets).await,
        seeded: tokio::fs::try_exists(&tail.offsets).await.unwrap_or(false),
        first: true,
        dirty: false,
        events: watch::never(),
        watching: None,
        resolved: None,
        misses: 0,
        backfill: MAX_BACKFILL,
        tail,
    };

    loop {
        if state.sweep().await.is_err() {
            // The writer has gone: the ceiling was reached, or the file could
            // not be opened. There is nothing left for this task to write to.
            return;
        }
        state.persist().await;
        if state.tail.stop.stopped() {
            return;
        }
        let wait = state.poll_after();
        tokio::select! {
            _ = state.tail.stop.wake.notified() => {}
            _ = state.events.recv() => {}
            _ = tokio::time::sleep(wait) => {}
        }
    }
}

/// The tailer's own state, kept out of [`Tail`] so the inputs stay obvious.
struct State {
    tail: Tail,
    cursors: Cursors,
    /// Whether a cursor file was there to load. See the module docs: a
    /// recording with history and no cursors starts at the end.
    seeded: bool,
    /// Whether this is the first sweep, which is the only one allowed to skip
    /// past a file's existing contents.
    first: bool,
    /// Whether the cursors have moved since they were last written.
    dirty: bool,
    events: FileEvents,
    /// The directories the watcher was pointed at, so it is only rebuilt when
    /// they change.
    watching: Option<Vec<PathBuf>>,
    /// The session id and transcript the last resolve found, so the projects
    /// directories are not re-scanned once per second for the whole session.
    resolved: Option<(String, ClaudeRoot, PathBuf)>,
    /// How many sweeps in a row have failed to find a transcript at all.
    misses: u32,
    /// How much of [`MAX_BACKFILL`] this recording has left to spend on the
    /// content its files already held when it first saw them.
    backfill: u64,
}

/// The writer is gone; there is nothing to record into.
struct Gone;

impl State {
    /// How long to wait before looking again.
    ///
    /// The poll interval, until a session turns out to have no transcript to
    /// follow at all — an id that was archived out of the lookup, or a
    /// `--session-id` claude never wrote under. Resolving costs a scan of both
    /// roots' project directories, so a session in that state is backed off to
    /// once every ten seconds rather than left scanning for the rest of its
    /// life. A resident's transcript normally appears within a turn, and one
    /// sweep of the ordinary interval catches it.
    fn poll_after(&self) -> Duration {
        POLL * self.misses.clamp(1, 10)
    }

    /// Copy whatever the session's files have gained.
    async fn sweep(&mut self) -> Result<(), Gone> {
        let Some((root, transcript)) = self.locate().await else {
            self.first = false;
            self.misses = self.misses.saturating_add(1);
            return Ok(());
        };
        self.misses = 0;
        self.rewatch(&transcript).await;

        self.follow_lines(root, &transcript, "main").await?;

        // The subagent directory: one transcript and one meta per child agent,
        // and both matter — the transcript is what the drill-down renders, the
        // meta is what links it to the `Task` call it hangs off. The walk is the
        // one the session page uses, so a workflow's agents (one level down)
        // are recorded too rather than silently skipped.
        for file in transcript.subagent_files().await {
            match file.kind {
                SubagentFileKind::Transcript => {
                    let label = format!("agent:{}", file.agent_id);
                    self.follow_lines(root, &file.path, &label).await?;
                }
                SubagentFileKind::Meta => {
                    let label = format!("agent-meta:{}", file.agent_id);
                    self.snapshot(root, &file.path, &label).await?;
                }
            }
        }

        // The checklist, which lives beside the config root rather than beside
        // the transcript, and is rewritten in place as tasks change state.
        let session = self.session();
        if let Some(tasks) = crate::sessions::checklist::tasks_dir(&self.tail.paths, root, &session) {
            for entry in list(&tasks).await {
                let name = entry.file_name().to_string_lossy().into_owned();
                if let Some(stem) = name.strip_suffix(".json") {
                    let label = format!("task:{stem}");
                    self.snapshot(root, &entry.path(), &label).await?;
                }
            }
        }
        self.first = false;
        Ok(())
    }

    /// The id the recorder is currently following.
    fn session(&self) -> String {
        self.tail.follow.lock().expect("recorder follow poisoned").clone()
    }

    /// Where this session's transcript is, re-resolving only when it has to.
    ///
    /// The lookup walks both roots' project directories, which is far too much
    /// to do once a second per live session — but it has to be redone when
    /// claude renames the session under us, and when the file it found has gone
    /// (a transcript that has not been written yet is the everyday case: a
    /// fresh session has no file until its first turn).
    ///
    /// It is [`crate::sessions::claude::find_claude_session`] rather than a
    /// scan of its own, so that the recorder follows exactly the file the rest
    /// of the server calls this session's transcript. One consequence worth
    /// knowing: an *archived* session is invisible to that lookup, so archiving
    /// a session that still has a resident stops its recording gaining
    /// transcript lines until it is unarchived.
    async fn locate(&mut self) -> Option<(ClaudeRoot, PathBuf)> {
        let session = self.session();
        if let Some((known, root, path)) = &self.resolved {
            if *known == session && tokio::fs::try_exists(path).await.unwrap_or(false) {
                return Some((*root, path.clone()));
            }
        }
        let found = crate::sessions::claude::find_claude_session(&self.tail.paths, &session).await?;
        self.resolved = Some((session, found.root, found.file_path.clone()));
        Some((found.root, found.file_path))
    }

    /// Point the watcher at the directories this session writes under.
    ///
    /// Both are watched recursively, which over-reports — every other session
    /// in the same project wakes this one — and that is the right trade: a
    /// spurious wake costs a sweep that finds nothing changed, while a missed
    /// one costs up to a second of timestamp accuracy in the recording.
    async fn rewatch(&mut self, transcript: &Path) {
        let Some(project) = transcript.parent().map(Path::to_path_buf) else {
            return;
        };
        let mut dirs = vec![project];
        if let Some(tasks) = self
            .resolved
            .as_ref()
            .and_then(|(session, root, _)| crate::sessions::checklist::tasks_dir(&self.tail.paths, *root, session))
        {
            if tokio::fs::try_exists(&tasks).await.unwrap_or(false) {
                dirs.push(tasks);
            }
        }
        if self.watching.as_deref() == Some(dirs.as_slice()) {
            return;
        }
        self.events = watch::watch_dirs(&dirs, DEBOUNCE);
        self.watching = Some(dirs);
    }

    /// Record every complete line `path` has gained since the last sweep.
    ///
    /// Only a cursor that is new or that moves marks the state dirty. A sweep
    /// that finds a file exactly as long as the last one has nothing to write
    /// down, and must leave the cursor file — and its modification time — alone:
    /// marking it dirty regardless rewrote one file per recorded session per
    /// second, with identical content, for as long as the session sat idle.
    async fn follow_lines(&mut self, root: ClaudeRoot, path: &Path, label: &str) -> Result<(), Gone> {
        let Some(rel) = self.relative(root, path) else { return Ok(()) };
        let key = format!("{}/{rel}", root.as_str());
        let mut offset = match self.cursors.lines.get(&key).copied() {
            Some(offset) => offset,
            None => {
                let offset = self.start_of(path).await;
                // A file met for the first time is checkpointed before anything
                // is read, and whether or not it has anything to read: leaving a
                // resolved offset unstored is how a file deliberately picked up
                // at its *end* gets picked up from the start on the very next
                // sweep — recording the history the cursor existed to skip,
                // twice. The checkpoint is also what a restart resumes from, so
                // it is written even when this file's length leaves nothing to
                // consume.
                self.cursors.lines.insert(key.clone(), offset);
                self.dirty = true;
                offset
            }
        };

        let Ok(mut file) = tokio::fs::File::open(path).await else {
            return Ok(());
        };
        let len = file.metadata().await.map(|meta| meta.len()).unwrap_or(0);
        if len < offset {
            // Shorter than it was: the file was replaced or truncated, which no
            // CLI does to a transcript but a restore or a manual edit will.
            // Starting again is the only reading that cannot silently splice
            // two different files together.
            self.emit(Event::Note {
                text: format!("{rel} shrank from {offset} to {len} bytes; following it from the start again"),
            })?;
            offset = 0;
            self.cursors.lines.insert(key.clone(), offset);
            self.dirty = true;
        }
        if len == offset {
            return Ok(());
        }
        if file.seek(std::io::SeekFrom::Start(offset)).await.is_err() {
            return Ok(());
        }
        let mut buffer = Vec::new();
        if (&mut file).take(MAX_CHUNK).read_to_end(&mut buffer).await.is_err() {
            return Ok(());
        }
        // Only whole lines: the tail of a transcript being written right now is
        // half an object, and recording it would make a recording that cannot
        // be parsed as one.
        let Some(end) = buffer.iter().rposition(|byte| *byte == b'\n') else {
            return Ok(());
        };
        let consumed = end + 1;
        for line in buffer[..consumed].split(|byte| *byte == b'\n') {
            if line.is_empty() {
                continue;
            }
            // Lossy, because a recording is JSON and JSON is UTF-8. A
            // transcript line that is not valid UTF-8 is already unrenderable
            // — [`droppen_sessions::util::LossyLines`] reads it exactly this way
            // — so this loses nothing the Session page would have shown.
            self.emit(Event::Transcript {
                file: label.to_string(),
                root: root.as_str().to_string(),
                path: rel.clone(),
                line: String::from_utf8_lossy(line).into_owned(),
            })?;
        }
        self.cursors.lines.insert(key, offset + consumed as u64);
        Ok(())
    }

    /// Record a whole file, if it is not the one already recorded.
    async fn snapshot(&mut self, root: ClaudeRoot, path: &Path, label: &str) -> Result<(), Gone> {
        let Some(rel) = self.relative(root, path) else { return Ok(()) };
        let key = format!("{}/{rel}", root.as_str());
        let Ok(meta) = tokio::fs::metadata(path).await else { return Ok(()) };
        let stamp = format!("{}:{}", meta.len(), mtime_ms(&meta));
        if self.cursors.snapshots.get(&key) == Some(&stamp) {
            return Ok(());
        }
        // Skipped rather than seeded: a snapshot is idempotent — replay writes
        // the file whole — so re-recording one that a previous run already had
        // costs a duplicate line and nothing else. That is a far better trade
        // than a checklist or an agent meta that never makes it into the
        // recording at all.
        let Ok(content) = tokio::fs::read(path).await else { return Ok(()) };
        self.emit(Event::Sidecar {
            file: label.to_string(),
            root: root.as_str().to_string(),
            path: rel,
            content: String::from_utf8_lossy(&content).into_owned(),
        })?;
        self.cursors.snapshots.insert(key, stamp);
        self.dirty = true;
        Ok(())
    }

    /// Where a file this tailer has never seen should be picked up.
    ///
    /// Two rules, and the first is the older one. A recording that already has
    /// content but no cursors cannot know what it holds, so its first sweep
    /// starts every file at the *end*: recording a duplicate would be silently
    /// wrong, and recording a gap is loudly incomplete.
    ///
    /// The second is a budget, and it is what stops a recorder switched on over
    /// a long session from spending its whole ceiling before it has witnessed
    /// anything. A recording's job is what happens from now on; the history is
    /// already on disk in the very file being read, and `replay` can be pointed
    /// at it. But a recording that begins in the middle of a sentence is hard
    /// to read, so a bounded tail of each file comes along — [`MAX_FILE_BACKFILL`]
    /// per file and [`MAX_BACKFILL`] over all of them — and everything older
    /// than that is announced rather than copied.
    ///
    /// The cut is moved forward to the next line boundary. A transcript is one
    /// JSON object per line and a recording that began mid-object would not
    /// parse as one.
    async fn start_of(&mut self, path: &Path) -> u64 {
        let len = tokio::fs::metadata(path).await.map(|meta| meta.len()).unwrap_or(0);
        if len == 0 {
            return 0;
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        if self.first && !self.tail.fresh && !self.seeded {
            let _ = self.emit(Event::Note {
                text: format!("no cursor file for a recording that already has content; {len} bytes of {name} were not recorded"),
            });
            return len;
        }
        let cut = budgeted_start(len, self.backfill);
        if cut == 0 {
            self.backfill = self.backfill.saturating_sub(len);
            return 0;
        }
        let start = line_start(path, cut, len).await;
        self.backfill = self.backfill.saturating_sub(len - start);
        let _ = self.emit(Event::Note {
            text: format!(
                "{name} already held {len} bytes; recording its last {} and leaving the {start} before them on disk",
                len - start
            ),
        });
        start
    }

    /// A file's path relative to its Claude config root.
    ///
    /// Root-relative rather than absolute, because that is exactly what replay
    /// needs: it rebuilds the same tree under a different `$HOME`, and a path
    /// carrying this machine's home directory would be useless there — as well
    /// as a login name in a file meant to be shared with a bug report.
    fn relative(&self, root: ClaudeRoot, path: &Path) -> Option<String> {
        let base = self.tail.paths.claude_root(root);
        let rel = path.strip_prefix(&base).ok()?;
        Some(rel.to_string_lossy().replace('\\', "/"))
    }

    fn emit(&self, event: Event) -> Result<(), Gone> {
        self.tail
            .tx
            .send(Line {
                v: SCHEMA,
                at: iso8601(SystemTime::now()),
                event,
            })
            .map_err(|_| Gone)
    }

    /// Write the cursors, if they moved.
    ///
    /// Best effort and unsynced: losing them costs a note and a gap in one
    /// recording, which is a far smaller thing than an `fsync` on every sweep
    /// of every live session.
    async fn persist(&mut self) {
        if !self.dirty {
            return;
        }
        self.dirty = false;
        self.seeded = true;
        match serde_json::to_vec(&self.cursors) {
            Ok(encoded) => {
                if let Err(error) = tokio::fs::write(&self.tail.offsets, encoded).await {
                    tracing::debug!(path = %self.tail.offsets.display(), %error, "cannot write a recording's cursors");
                }
            }
            Err(error) => tracing::warn!(%error, "cannot encode a recording's cursors"),
        }
    }
}

/// The start of the first whole line at or after `cut`.
///
/// `len` — the end of the file — is the answer when there is no line boundary
/// to be had, which means a single line longer than [`MAX_CHUNK`]. Recording
/// half of it would be worse than recording none of it, and the next sweep
/// picks the file up whole from there.
async fn line_start(path: &Path, cut: u64, len: u64) -> u64 {
    if cut == 0 {
        return 0;
    }
    let Ok(mut file) = tokio::fs::File::open(path).await else { return len };
    if file.seek(std::io::SeekFrom::Start(cut)).await.is_err() {
        return len;
    }
    let mut buffer = Vec::new();
    if file.take(MAX_CHUNK).read_to_end(&mut buffer).await.is_err() {
        return len;
    }
    match buffer.iter().position(|byte| *byte == b'\n') {
        Some(offset) => cut + offset as u64 + 1,
        None => len,
    }
}

/// Read the cursors, treating anything unreadable as none.
async fn load(path: &Path) -> Cursors {
    let Ok(raw) = tokio::fs::read(path).await else {
        return Cursors::default();
    };
    serde_json::from_slice(&raw).unwrap_or_default()
}

/// The entries of a directory that may not exist.
async fn list(dir: &Path) -> Vec<tokio::fs::DirEntry> {
    let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
        return vec![];
    };
    let mut found = Vec::new();
    while let Ok(Some(entry)) = entries.next_entry().await {
        found.push(entry);
    }
    // Stable order, so a recording of two agents that appeared in one sweep
    // reads the same on every machine.
    found.sort_by_key(|entry| entry.file_name());
    found
}

#[cfg(test)]
mod tests;
