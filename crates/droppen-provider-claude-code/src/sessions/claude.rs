//! Claude Code session discovery.
//!
//! Port of the discovery half of the former TypeScript server's `claude.ts`: scan
//! `~/.claude/projects/*/<uuid>.jsonl`, derive a title/cwd/branch from the head
//! (plus the newest `custom-title` in the tail), then overlay live-process
//! status and the agent name from `~/.claude/sessions/*.json`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use futures_util::future::BoxFuture;
use serde_json::Value;

use droppen_sessions::context::ContextUsage;
use droppen_sessions::sources::{TokenUsage, UsageFile, UsageFold};
use super::transcript::content_blocks;
use droppen_sessions::util::{self, read_tail_lines, try_parse, FileCache};
use droppen_sessions::{SessionStatus, SessionSummary, Source};
use crate::claude_roots;
use droppen_instance::paths::{ClaudeRoot, Paths};
use droppen_base::time::mtime_ms;

pub mod archive;
pub mod continuation;
pub mod tool_display;

mod activity;
mod lookup;
mod summary;

pub use activity::{claude_activity, claude_activity_status, live_claude_sessions, ClaudeActivity, LiveClaude};
use lookup::claude_disk_presence;
pub(crate) use lookup::find_claude_session_file_including_archived;
pub use lookup::{
    archived_ids, count_claude_sessions, find_claude_session, find_claude_session_file, find_in_root, is_session_id,
    list_archived_claude_sessions, list_claude_sessions, load_claude_summary, probe_in_root, ClaudeSessionFile,
};
// `pub(super)` before the split, so it keeps that reach; nothing outside `claude` calls it today.
#[allow(unused_imports)]
pub(super) use summary::mark_owned;
pub use summary::{scope_of, summarize_file};

/// Claude Code's transcripts, for [`droppen_sessions::TranscriptSources`]: the sessions in
/// both roots' projects directories, and the parser of their main chain.
pub struct ClaudeCodeSessions;

impl ClaudeCodeSessions {
    /// Record that this instance created claude session `id`, in its ownership
    /// registry ([`droppen_sessions::owned_sessions::OwnedSessions::record`]): for a session
    /// whose transcript lands in a root this server does not own.
    pub async fn record_owned(&self, paths: &Paths, id: &str) -> std::io::Result<()> {
        droppen_sessions::owned_sessions::OwnedSessions::record(paths, self, id).await
    }

    /// Drop claude entries whose transcript is not in any root this server reads.
    ///
    /// Two things put one there. A claude id is recorded *before* the spawn, so a
    /// launch that failed leaves an entry for a session that never existed; and a
    /// transcript the user deletes leaves one for a session that no longer does.
    /// Neither is harmful — nothing lists an id with no file — but the registry is
    /// the one piece of ownership state that cannot be rebuilt from the filesystem,
    /// so it should not accumulate forever either.
    ///
    /// **Boot only, and under the instance lock**, rather than on every load: the
    /// check is a directory scan per id, and the read path runs once per list
    /// refresh for every attached client. There is a narrow race — a server
    /// restarted in the moment between a claude id being recorded and its CLI
    /// writing the first line would prune it — and the cost of losing it is that the
    /// session lists as external: still readable here, and still the user's own to
    /// continue with `claude --resume`, but no longer sendable from this server.
    ///
    /// Codex entries are deliberately left alone. `~/.codex` hides archived and
    /// subagent threads from every lookup cheap enough to run here, so "not found"
    /// there does not mean "gone", and disowning a thread the user merely archived
    /// would be worse than keeping a stale line.
    pub async fn prune_owned(&self, paths: &Paths) {
        let owned = droppen_sessions::owned_sessions::read(paths).await;
        let candidates: Vec<String> = owned.ids(Source::Claude).map(str::to_owned).collect();
        self.prune_owned_candidates(paths, &candidates, &std::collections::HashSet::new()).await;
    }

    /// Snapshot the session ids currently recorded as owned by this instance
    /// for Claude Code (used before binding the listener so background boot
    /// pruning never races freshly created sessions).
    pub async fn owned_ids(&self, paths: &Paths) -> Vec<String> {
        droppen_sessions::owned_sessions::read(paths)
            .await
            .ids(Source::Claude)
            .map(str::to_owned)
            .collect()
    }

    /// Like [`Self::prune_owned`], restricting pruning to `candidates`
    /// snapshotted before the server started accepting requests (so a
    /// background boot prune can never race a freshly created session whose
    /// transcript has not hit disk yet) and preserving any id in `keep_ids`
    /// (for example, orphans whose `composer_prefs` or `agent_names` rows were
    /// deferred to a subsequent boot pass by the prune batch cap).
    pub async fn prune_owned_candidates(
        &self,
        paths: &Paths,
        candidates: &[String],
        keep_ids: &std::collections::HashSet<String>,
    ) {
        let ids: Vec<&str> = candidates
            .iter()
            .map(String::as_str)
            .filter(|id| !keep_ids.contains(*id))
            .collect();
        if ids.is_empty() {
            return;
        }
        let mut stale: Vec<&str> = Vec::new();
        for id in ids {
            if !claude_disk_presence(paths, id).await.treat_as_present() {
                stale.push(id);
            }
        }
        if stale.is_empty() {
            return;
        }
        for id in &stale {
            if let Err(error) = droppen_sessions::owned_sessions::forget(paths, Source::Claude, id).await {
                tracing::warn!(session = %id, %error, "cannot drop a stale ownership entry");
                return;
            }
        }
        tracing::info!(
            dropped = stale.len(),
            "dropped ownership entries for claude sessions that no longer exist"
        );
    }
}

/// What a Claude root's `projects` directory says about the sessions in it.
trait ProjectsDirExt {
    /// Whether it holds a session transcript (`<project>/<id>.jsonl`).
    fn has_transcript(&self) -> bool;
}

impl ProjectsDirExt for Path {
    fn has_transcript(&self) -> bool {
        let Ok(projects) = std::fs::read_dir(self) else {
            return false;
        };
        projects.flatten().any(|project| {
            std::fs::read_dir(project.path()).is_ok_and(|mut files| {
                files.any(|file| file.is_ok_and(|file| file.path().extension().is_some_and(|ext| ext == "jsonl")))
            })
        })
    }
}

impl droppen_sessions::Transcripts for ClaudeCodeSessions {
    fn source(&self) -> Source {
        Source::Claude
    }

    fn list<'a>(&'a self, paths: &'a Paths, bindings: &'a BTreeMap<String, String>) -> BoxFuture<'a, Vec<SessionSummary>> {
        Box::pin(list_claude_sessions(paths, bindings))
    }

    fn list_archived<'a>(&'a self, paths: &'a Paths, bindings: &'a BTreeMap<String, String>) -> BoxFuture<'a, Vec<SessionSummary>> {
        Box::pin(list_archived_claude_sessions(paths, bindings))
    }

    /// Any transcript in the instance's own Claude root, without reading one.
    fn has_own_sessions<'a>(&'a self, paths: &'a Paths) -> BoxFuture<'a, bool> {
        let projects = claude_roots::ClaudeRoots::of(paths).projects_dir(ClaudeRoot::Managed);
        Box::pin(async move {
            tokio::task::spawn_blocking(move || projects.has_transcript())
                .await
                .unwrap_or(true)
        })
    }

    fn find<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, Option<SessionSummary>> {
        Box::pin(load_claude_summary(paths, id))
    }

    fn is_archived<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async move { archived_ids(paths).await.contains(id) })
    }

    // Found without building the row: the row summarizes the file and applies
    // the live overlay, and reading the transcript needs neither.
    fn find_file<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, Option<PathBuf>> {
        Box::pin(find_claude_session_file(paths, id))
    }

    fn find_file_including_archived<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, Option<PathBuf>> {
        Box::pin(find_claude_session_file_including_archived(paths, id))
    }

    fn transcript_disk_presence<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, droppen_sessions::DiskPresence> {
        Box::pin(claude_disk_presence(paths, id))
    }

    // Managed first and archived hidden, as every lookup by id finds it.
    fn find_root<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, Option<ClaudeRoot>> {
        Box::pin(async move { Some(find_claude_session(paths, id).await?.root) })
    }

    // The main chain only: a subagent's sidechain is read as its own transcript.
    fn parse<'a>(&'a self, paths: &'a Paths, file_path: &'a Path) -> BoxFuture<'a, std::io::Result<Vec<util::TranscriptItem>>> {
        Box::pin(super::transcript::parse_claude_transcript(paths, file_path, false))
    }

    fn cli_choice<'a>(&'a self, file_path: &'a Path) -> BoxFuture<'a, Option<droppen_sessions::CliChoice>> {
        Box::pin(read_cli_choice(file_path))
    }

    fn external_reason(&self) -> String {
        "this session was not started by this instance; continue it where it was started".to_string()
    }

    // The live claude the probe sees may be one the user has open in their own
    // terminal, whatever it is doing.
    fn live_block(&self, status: SessionStatus) -> Option<String> {
        (status != SessionStatus::Idle).then(|| "attached to a live local Claude Code process".into())
    }

    // A session with no recorded root predates multi-root discovery, so it can
    // only be in the local one.
    fn detail_root(&self, summary: &SessionSummary) -> Option<ClaudeRoot> {
        Some(summary.claude_root.unwrap_or(ClaudeRoot::Local))
    }

    fn foreign_sessions(&self) -> bool {
        true
    }

    // The row is all a claude session needs: a sibling lists one on the local
    // login as external, which is what it is to that sibling.
    fn on_owned<'a>(&'a self, _paths: &'a Paths, _id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(std::future::ready(()))
    }

    // Both roots' projects directories, made first: on a fresh install the
    // managed root does not exist yet, and without a watch on it account
    // sessions would wait for a restart. An unwritable home falls back to the
    // poll interval.
    fn watch_dirs<'a>(&'a self, paths: &'a Paths) -> BoxFuture<'a, Vec<PathBuf>> {
        Box::pin(async move {
            let dirs: Vec<PathBuf> = claude_roots::ClaudeRoots::of(paths).projects_dirs().into_iter().map(|(_, dir)| dir).collect();
            for dir in &dirs {
                let _ = tokio::fs::create_dir_all(dir).await;
            }
            dirs
        })
    }

    fn subagents(&self) -> Option<&dyn droppen_sessions::sidecars::Subagents> {
        Some(self)
    }

    // The main chain's parse goes on from the last one (`transcript`).
    fn resumable(&self) -> Option<&dyn droppen_sessions::resume::Resumable> {
        Some(self)
    }

    fn checklists(&self) -> Option<&dyn droppen_sessions::sidecars::Checklists> {
        Some(self)
    }

    fn children<'a>(&'a self, _paths: &'a Paths, sessions: Vec<&'a mut SessionSummary>, marks: &'a BTreeMap<String, String>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            for session in sessions {
                session.children = self.subagent_tree(session, marks).await;
            }
        })
    }

    fn context<'a>(&'a self, file_path: &'a Path) -> BoxFuture<'a, Option<droppen_sessions::context::ContextUsage>> {
        Box::pin(read_claude_context(file_path))
    }

    // Each non-empty `text` block of a main-chain `assistant` entry.
    // `isSidechain` is a subagent talking to itself, and `thinking` / `tool_use`
    // are the model working. A `<synthetic>` entry — the CLI writing in the
    // model's voice: a rate-limit wall, an API error — *does* count: it is the
    // last thing the session said, and a session that stopped on a limit is
    // exactly one the user needs to see has stopped.
    fn spoken_texts(&self, entry: &serde_json::Map<String, Value>) -> Vec<String> {
        let keep = |text: &str| {
            let text = text.trim();
            (!text.is_empty()).then(|| text.to_string())
        };
        if entry.get("isSidechain") == Some(&Value::Bool(true)) || entry.get("type").and_then(Value::as_str) != Some("assistant") {
            return Vec::new();
        }
        content_blocks(entry.get("message"))
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|block| block.get("text").and_then(Value::as_str).and_then(keep))
            .collect()
    }

    // Claude keeps one flat `<uuid>.jsonl` per session under each project dir, and
    // both config roots contribute: usage is per machine, not per login.
    fn usage_files<'a>(&'a self, paths: &'a Paths, cutoff_ms: f64) -> BoxFuture<'a, Vec<UsageFile>> {
        Box::pin(async move {
            let mut out = Vec::new();
            for (_, projects) in crate::claude_roots::ClaudeRoots::of(&paths).projects_dirs() {
                let Ok(mut roots) = tokio::fs::read_dir(&projects).await else { continue };
                while let Ok(Some(project)) = roots.next_entry().await {
                    let Ok(mut files) = tokio::fs::read_dir(project.path()).await else {
                        continue;
                    };
                    while let Ok(Some(file)) = files.next_entry().await {
                        let path = file.path();
                        if !util::is_jsonl(&path) {
                            continue;
                        }
                        if let Some(reference) = UsageFile::stat(path, cutoff_ms).await {
                            out.push(reference);
                        }
                    }
                }
            }
            out
        })
    }

    fn usage_fold(&self) -> Box<dyn UsageFold> {
        Box::new(ClaudeUsage)
    }
}

/// Claude assistant entries carry per-message `message.usage` + `message.model`.
struct ClaudeUsage;

impl UsageFold for ClaudeUsage {
    fn fold(&mut self, entry: &serde_json::Map<String, Value>) -> Option<TokenUsage> {
        if entry.get("type").and_then(Value::as_str) != Some("assistant") {
            return None;
        }
        let Some(message) = entry.get("message").and_then(Value::as_object) else {
            return None;
        };
        let Some(usage) = message.get("usage").and_then(Value::as_object) else {
            return None;
        };
        let Some(date) = util::date_of(entry) else { return None };
        let model = message.get("model").and_then(Value::as_str).unwrap_or("unknown");
        let delta = TokenUsage {
            date,
            model: model.to_string(),
            input: util::num(usage.get("input_tokens")),
            output: util::num(usage.get("output_tokens")),
            cache_read: util::num(usage.get("cache_read_input_tokens")),
            cache_write: util::num(usage.get("cache_creation_input_tokens")),
        };
        if delta.total() == 0.0 {
            return None;
        }
        Some(delta)
    }
}

/// The model Claude Code names on an entry it wrote itself, in the model's
/// place.
const SYNTHETIC_MODEL: &str = "<synthetic>";

/// The model/effort/permission a session last ran with, read back from its
/// transcript's end however far that takes ([`droppen_sessions::CliChoice::read_back`]).
///
/// Claude writes the model and effort on every assistant entry — but one tool
/// result can be over a MB, and a run of them pushes the last such entry out
/// of any fixed tail. Its own `<synthetic>` entries (a usage limit, an API
/// error it reports in the session) are the CLI talking, not a model: they
/// name none the session runs.
pub async fn read_cli_choice(file_path: &Path) -> Option<droppen_sessions::CliChoice> {
    droppen_sessions::CliChoice::read_back(
        file_path,
        &["\"type\":\"assistant\"", "\"type\":\"user\""],
        |entry| {
            if entry.get("type").and_then(Value::as_str) != Some("assistant") || entry.get("isSidechain") == Some(&Value::Bool(true)) {
                return None;
            }
            let model = entry
                .get("message")
                .and_then(Value::as_object)
                .and_then(|message| message.get("model"))
                .and_then(Value::as_str);
            if model == Some(SYNTHETIC_MODEL) {
                return None;
            }
            let model = model.map(str::to_owned);
            let effort = entry.get("effort").and_then(Value::as_str).map(str::to_owned);
            (model.is_some() || effort.is_some()).then_some((model, effort))
        },
        user_permission,
    )
    .await
}

/// The mode the last user turn ran under, if the transcript records it.
///
/// Current Claude Code writes `permissionMode` on every real user entry — a
/// prompt, not a tool result, not a system reminder, not the transcript of an
/// interruption or a compaction. The newest such entry settles the reading
/// even when it has no `permissionMode`: an older CLI recorded it only on the
/// session's first prompt, and copying that value would let a mode the session
/// later narrowed away come back with the next message. A subagent's own
/// entries are its context, not this session's mode.
fn user_permission(entry: &serde_json::Map<String, Value>) -> Option<Option<String>> {
    if entry.get("type").and_then(Value::as_str) != Some("user")
        || entry.get("isSidechain") == Some(&Value::Bool(true))
        || entry.get("isMeta") == Some(&Value::Bool(true))
        || entry.get("isCompactSummary") == Some(&Value::Bool(true))
    {
        return None;
    }
    let prompt = match entry.get("message").and_then(Value::as_object).and_then(|message| message.get("content")) {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => return None,
    };
    let prompt = prompt.trim();
    // A stop leaves this as a user entry; it is the CLI's own record of the
    // interrupt, not a turn that ran under any mode.
    if prompt.is_empty() || prompt.starts_with("[Request interrupted by user") {
        return None;
    }
    Some(entry.get("permissionMode").and_then(Value::as_str).map(str::to_owned))
}

/// Bounded `(mtime, size)` cache for [`read_claude_context`] (caching `None`
/// too so sessions without usage entries do not re-read 128 KiB every 2 s).
static CONTEXT_CACHE: LazyLock<FileCache<Option<ContextUsage>>> = LazyLock::new(|| FileCache::new(512));

/// Claude's occupancy: the last main-chain assistant entry that carries a usage.
///
/// Everything the request carried *in* counts — fresh input, what was replayed
/// out of the cache, and what was written into it — because all three occupy the
/// window. Sidechain entries are a subagent's own context, not this session's.
async fn read_claude_context(file_path: &Path) -> Option<ContextUsage> {
    let meta = tokio::fs::metadata(file_path).await.ok()?;
    let (mtime, size) = (mtime_ms(&meta), meta.len());
    if let Some(cached) = CONTEXT_CACHE.get(file_path, mtime, size) {
        return cached;
    }
    let lines = read_tail_lines(file_path, droppen_sessions::context::TAIL_BYTES).await.ok()?;
    let mut found = None;
    for line in lines.iter().rev() {
        let Some(entry) = try_parse(line) else { continue };
        if entry.get("type").and_then(Value::as_str) != Some("assistant") || entry.get("isSidechain") == Some(&Value::Bool(true)) {
            continue;
        }
        let Some(message) = entry.get("message").and_then(Value::as_object) else {
            continue;
        };
        let Some(usage) = message.get("usage").and_then(Value::as_object) else {
            continue;
        };
        let field = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or(0);
        let tokens = field("input_tokens") + field("cache_read_input_tokens") + field("cache_creation_input_tokens");
        if tokens > 0 {
            let model = message.get("model").and_then(Value::as_str).map(str::to_owned);
            found = Some(ContextUsage { tokens, window: None, model });
            break;
        }
    }
    CONTEXT_CACHE.put(file_path, mtime, size, found.clone());
    found
}

#[cfg(test)]
mod tests;
