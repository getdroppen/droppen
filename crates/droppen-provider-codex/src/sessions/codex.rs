//! Codex session discovery and transcripts.
//!
//! Port of the former TypeScript server's `codex.ts`. Discovery has two
//! independent paths and the fallback is not a degraded copy of the first:
//!
//! * **The state database.** Codex keeps a thread index in
//!   `~/.codex/state_5.sqlite`, and it is preferred because it is the only place
//!   that knows which threads are archived or belong to a subagent — both of
//!   which must stay hidden. It also carries the user-visible title and the
//!   git branch, neither of which appears in a rollout file.
//! * **Scanning `~/.codex/sessions`.** When the database is missing or its
//!   schema has moved on, every `rollout-*.jsonl` is walked instead and a title
//!   is derived from the first real user message, with `session_index.jsonl`
//!   supplying thread names when it exists.
//!
//! Either way a rollout may be compressed. Codex compresses one idle for a week
//! to `rollout-*.jsonl.zst` and deletes the plain file, its database still
//! naming that, and decompresses it again before it next appends. A thread's
//! row names the plain file whichever form is on disk, so a change of form
//! changes nothing above the readers, which find the form that is there
//! ([`droppen_sessions::compressed`]).
//!
//! Neither path can report a live process: Codex has no pid registry, so
//! "running" is inferred from how recently the transcript was written and what
//! the last entry in it was.
//!
//! Assistant file mentions use the same existence and home-directory checks as
//! Claude transcripts, including Codex's structured file-citation directives.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use droppen_base::time::now_ms;
use droppen_instance::paths::Paths;
use droppen_sessions::children::ReadMarksExt;
use droppen_sessions::compressed;
use droppen_sessions::resume::Resumable;
use droppen_sessions::sources::{TokenUsage, UsageFile, UsageFold};
use droppen_sessions::util::{date_of, is_jsonl, num, read_tail_lines, try_parse, TranscriptItem};
use droppen_sessions::{owned_sessions, CliChoice, SessionStatus, SessionSummary, Source};
use futures_util::future::BoxFuture;
use serde_json::Value;

mod listing;
mod state_db;
mod transcript;

pub use listing::{count_codex_sessions, find_codex_session, list_archived_codex_sessions, list_codex_sessions};
pub(super) use listing::rollout_ids;
pub(crate) use state_db::{has_active_subagent_threads, open_state_db};
pub use transcript::{file_citations, parse_codex_transcript, read_codex_cli_choice, read_codex_transcript};

use listing::{find_codex_session_file_including_archived, is_codex_archived};
use state_db::{codex_children, codex_disk_presence, spawned_threads, SpawnedThread};
use transcript::read_codex_context;

#[cfg(test)]
use droppen_sessions::children::SessionChildStatus;
#[cfg(test)]
use droppen_sessions::util::{make_item, ItemKind, Role};
#[cfg(test)]
use droppen_sessions::SessionScope;
#[cfg(test)]
use listing::{file_meta, meta_to_summary, with_codex_status, FileMeta, META_CACHE};
#[cfg(test)]
use state_db::FAILED;

/// The files in `~/.codex` that only the session list and the model list read:
/// Codex's thread index, its per-thread name index and its model cache.
/// `~/.codex` itself and its `sessions/` are shared ([`Paths::codex_dir`]).
#[derive(Debug, Clone)]
pub struct CodexHome(PathBuf);

impl CodexHome {
    /// `~/.codex` of the home `paths` names.
    pub fn of(paths: &Paths) -> Self {
        Self(paths.codex_dir())
    }

    /// Codex's thread index database: the newest `state_<N>.sqlite` in
    /// `~/.codex`, falling back to `state_5.sqlite` when none exists yet.
    pub fn state_db(&self) -> PathBuf {
        self.latest_state_db()
            .ok()
            .flatten()
            .unwrap_or_else(|| self.0.join("state_5.sqlite"))
    }

    /// Codex's optional per-thread name index.
    pub fn session_index(&self) -> PathBuf {
        self.0.join("session_index.jsonl")
    }

    /// Codex's configuration file (`~/.codex/config.toml`).
    pub fn config(&self) -> PathBuf {
        self.0.join("config.toml")
    }

    /// Codex's cache of the models its backend offers.
    pub fn models_cache(&self) -> PathBuf {
        self.0.join("models_cache.json")
    }
}

/// Codex has no reliable live-process registry, so anything untouched for this
/// long counts as idle; recent files get their tail inspected.
const ACTIVE_WINDOW_MS: i64 = 15 * 60 * 1000;
/// `readTailLines`' default in the former TypeScript server's `util.ts`.
const TAIL_BYTES: u64 = 64 * 1024;

/// Is this session doing anything, judged from the tail of its transcript?
async fn codex_status(file_path: &Path, updated_ms: i64) -> SessionStatus {
    if now_ms() - updated_ms > ACTIVE_WINDOW_MS {
        return SessionStatus::Idle;
    }
    let Ok(lines) = read_tail_lines(file_path, TAIL_BYTES).await else {
        return SessionStatus::Idle;
    };
    for line in lines.iter().rev() {
        let Some(entry) = try_parse(line) else { continue };
        let Some(payload) = entry.get("payload").and_then(Value::as_object) else {
            continue;
        };
        let kind = payload.get("type").and_then(Value::as_str);
        let role = payload.get("role").and_then(Value::as_str);
        match entry.get("type").and_then(Value::as_str) {
            Some("event_msg") => match kind {
                Some("agent_message") | Some("turn_aborted") | Some("task_complete") => return SessionStatus::Waiting,
                Some("user_message") | Some("task_started") => return SessionStatus::Running,
                // token_count and friends carry no signal.
                _ => continue,
            },
            Some("response_item") => {
                return match kind {
                    Some("message") if role == Some("assistant") => SessionStatus::Waiting,
                    Some("message") => SessionStatus::Running,
                    // Tool calls, outputs, reasoning: still working.
                    _ => SessionStatus::Running,
                };
            }
            _ => continue,
        }
    }
    SessionStatus::Idle
}

/// How many rollout files the in-memory tier holds before it is emptied.
///
/// The same unbounded-growth fix, and the same reasoning, as `claude.rs`'s cap
/// of the same name: nothing ever dropped the entry for a rollout
/// that had been deleted, and a clear now costs a `stat` and an index lookup
/// rather than a re-read of a 512 KiB head.
const CACHE_MAX: usize = 2048;

/// `rollout-2026-05-09T16-39-49-<uuid>.jsonl` -> `<uuid>`, and the same for
/// the `.jsonl.zst` Codex compresses it to.
fn id_from_file_name(name: &str) -> Option<String> {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(r"^rollout-.*-([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})\.jsonl(?:\.zst)?$")
            .expect("valid rollout pattern")
    });
    re.captures(name).map(|caps| caps[1].to_string())
}

/// Whether a message is Codex's own injected preamble rather than the user's words.
pub(crate) fn is_wrapper_text(text: &str) -> bool {
    const PREFIXES: [&str; 8] = [
        "# AGENTS.md instructions",
        "<codex_internal_context",
        "<recommended_plugins",
        "<environment_context>",
        "<user_instructions>",
        "<turn_context>",
        "<permissions",
        "<app_context",
    ];
    let trimmed = text.trim_start();
    PREFIXES.iter().any(|prefix| trimmed.starts_with(prefix))
}

/// Codex's transcripts, for [`droppen_sessions::TranscriptSources`]: the rollouts under
/// `~/.codex`, found through its state database or by walking them.
pub struct CodexSessions;

impl CodexSessions {
    /// Record that this instance made thread `id`: in its ownership registry,
    /// then as a claim in the shared directory ([`super::codex_claims::claim`],
    /// this reader's [`on_owned`](droppen_sessions::Transcripts::on_owned)).
    /// [`OwnedSessions::record`](owned_sessions::OwnedSessions::record) writes
    /// every row and runs the step after it, so the two cannot drift.
    ///
    /// The registry's outcome is the answer. The claim is a separate,
    /// best-effort copy of what was just recorded, and it is re-attempted on a
    /// second `record_owned` of the same id precisely so a claim that failed to
    /// land once is not permanent.
    pub async fn record_owned(&self, paths: &Paths, id: &str) -> std::io::Result<()> {
        owned_sessions::OwnedSessions::record(paths, self, id).await
    }
}

impl droppen_sessions::Transcripts for CodexSessions {
    fn source(&self) -> Source {
        Source::Codex
    }

    /// False: codex keeps every thread in the user's own `~/.codex`, so there
    /// is no root of the server's own to look in. The threads this server
    /// started are in its ownership records, which the guide reads first.
    fn has_own_sessions<'a>(&'a self, _paths: &'a Paths) -> BoxFuture<'a, bool> {
        Box::pin(async { false })
    }

    fn list<'a>(&'a self, paths: &'a Paths, bindings: &'a BTreeMap<String, String>) -> BoxFuture<'a, Vec<SessionSummary>> {
        Box::pin(async move {
            let mut sessions = list_codex_sessions(paths).await;
            // The claude discovery applies the bindings itself, inside the root walk it
            // has to do anyway; codex has no such walk, so its rows are matched up here.
            // Either way the field means the same thing and is filled from the same
            // table — a client reading `accountId` must not have to ask which CLI wrote
            // the row.
            for session in &mut sessions {
                session.account_id = bindings.get(&session.id).cloned();
            }
            sessions
        })
    }

    fn list_archived<'a>(&'a self, paths: &'a Paths, bindings: &'a BTreeMap<String, String>) -> BoxFuture<'a, Vec<SessionSummary>> {
        Box::pin(async move {
            let mut sessions = list_archived_codex_sessions(paths).await;
            for session in &mut sessions {
                session.account_id = bindings.get(&session.id).cloned();
            }
            sessions
        })
    }

    // Also what `find_file` reads the path off: a database row, and a status
    // read of one 64 KiB tail for a recent rollout only, cheap enough not to
    // need a lookup of its own.
    fn find<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, Option<SessionSummary>> {
        Box::pin(find_codex_session(paths, id))
    }

    fn is_archived<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(is_codex_archived(paths, id))
    }

    fn find_file_including_archived<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, Option<PathBuf>> {
        Box::pin(find_codex_session_file_including_archived(paths, id))
    }

    fn transcript_disk_presence<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, droppen_sessions::DiskPresence> {
        Box::pin(codex_disk_presence(paths, id))
    }

    // A codex thread lives under `~/.codex`, in no Claude root.
    fn find_root<'a>(&'a self, _paths: &'a Paths, _id: &'a str) -> BoxFuture<'a, Option<droppen_instance::paths::ClaudeRoot>> {
        Box::pin(std::future::ready(None))
    }

    fn parse<'a>(&'a self, paths: &'a Paths, file_path: &'a Path) -> BoxFuture<'a, std::io::Result<Vec<TranscriptItem>>> {
        Box::pin(parse_codex_transcript(paths, file_path))
    }

    // A rollout's parse goes on from the last one ([`read_codex_transcript`]).
    fn resumable(&self) -> Option<&dyn Resumable> {
        Some(self)
    }

    fn cli_choice<'a>(&'a self, file_path: &'a Path) -> BoxFuture<'a, Option<CliChoice>> {
        Box::pin(read_codex_cli_choice(file_path))
    }

    // A killed Codex process may never append `turn_aborted`, leaving a recent
    // `task_started` as the rollout's last word.
    fn settles_reaped_runs(&self) -> bool {
        true
    }

    fn external_reason(&self) -> String {
        "this codex session was started elsewhere; continue it where it was started".to_string()
    }

    fn live_block(&self, status: SessionStatus) -> Option<String> {
        (status == SessionStatus::Running).then(|| "session is currently running".into())
    }

    fn foreign_sessions(&self) -> bool {
        true
    }

    // One `~/.codex` for every instance: the claim is what tells the siblings
    // the thread is this one's.
    fn on_owned<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(super::codex_claims::claim(paths, id))
    }

    fn watch_dirs<'a>(&'a self, paths: &'a Paths) -> BoxFuture<'a, Vec<PathBuf>> {
        Box::pin(std::future::ready(vec![paths.codex_sessions()]))
    }

    fn context<'a>(&'a self, file_path: &'a Path) -> BoxFuture<'a, Option<droppen_sessions::context::ContextUsage>> {
        Box::pin(read_codex_context(file_path))
    }

    // Each non-empty text part of an assistant `message` payload, minus the
    // injected wrappers (`<environment_context>`, `AGENTS.md`, …), which are
    // instructions rather than speech. `reasoning` and tool calls are not
    // messages, and an `event_msg` is an echo of a `response_item` already
    // read. Codex has no sidechain of its own: a subagent thread is a separate
    // rollout file, hidden from the list by discovery.
    fn spoken_texts(&self, entry: &serde_json::Map<String, Value>) -> Vec<String> {
        let keep = |text: &str| {
            let text = text.trim();
            (!text.is_empty()).then(|| text.to_string())
        };
        if entry.get("type").and_then(Value::as_str) != Some("response_item") {
            return Vec::new();
        }
        let Some(payload) = entry.get("payload").and_then(Value::as_object) else {
            return Vec::new();
        };
        if payload.get("type").and_then(Value::as_str) != Some("message") || payload.get("role").and_then(Value::as_str) != Some("assistant") {
            return Vec::new();
        }
        payload
            .get("content")
            .and_then(Value::as_array)
            .map(|parts| {
                parts
                    .iter()
                    .filter_map(|part| part.get("text").and_then(Value::as_str))
                    .filter(|text| !is_wrapper_text(text))
                    .filter_map(keep)
                    .collect()
            })
            .unwrap_or_default()
    }

    // Codex nests rollouts under `sessions/YYYY/MM/DD`, so the tree is walked.
    // A rollout compressed after a week of quiet still counts, once, by its
    // plain path, and Codex keeps its mtime, so it counts for the days it ran.
    //
    // An explicit stack rather than recursion: a recursive `async fn` needs its
    // future boxed at every level, which buys nothing here.
    fn usage_files<'a>(&'a self, paths: &'a Paths, cutoff_ms: f64) -> BoxFuture<'a, Vec<UsageFile>> {
        Box::pin(async move {
            let mut out = Vec::new();
            let mut seen = HashSet::new();
            let mut pending = vec![paths.codex_sessions()];
            while let Some(dir) = pending.pop() {
                let Ok(mut entries) = tokio::fs::read_dir(&dir).await else { continue };
                while let Ok(Some(entry)) = entries.next_entry().await {
                    let path = entry.path();
                    let Ok(file_type) = entry.file_type().await else { continue };
                    if file_type.is_dir() {
                        pending.push(path);
                    } else if is_jsonl(&path) || compressed::is_compressed(&path) {
                        let plain = compressed::plain_path(&path);
                        if !seen.insert(plain.clone()) {
                            continue;
                        }
                        if let Some(reference) = UsageFile::stat(plain, cutoff_ms).await {
                            out.push(reference);
                        }
                    }
                }
            }
            out
        })
    }

    fn usage_fold(&self) -> Box<dyn UsageFold> {
        Box::new(CodexUsage::default())
    }

    // Codex runs a subagent as a thread of its own and records the edge in
    // its state database (`thread_spawn_edges`). The thread is a session and
    // opens by its id; the list keeps it out of the top level and shows it
    // here instead. The edges are one table for every session, so they are
    // read once for all of them.
    fn children<'a>(&'a self, paths: &'a Paths, sessions: Vec<&'a mut SessionSummary>, marks: &'a BTreeMap<String, String>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            droppen_sessions::index::install(paths);
            let codex_threads = spawned_threads(paths).await;
            let mut threads_by_parent: HashMap<&str, Vec<&SpawnedThread>> = HashMap::new();
            for thread in &codex_threads {
                threads_by_parent.entry(thread.parent_id.as_str()).or_default().push(thread);
            }
            for session in sessions {
                session.children = codex_children(&session.id, &threads_by_parent, marks, marks.read_at(Source::Codex, &session.id), 0).await;
            }
        })
    }
}

/// Codex emits *cumulative* `token_count` events; the per-turn delta lives in
/// `last_token_usage`, and the active model comes from the preceding
/// `turn_context`. Events can repeat, so only a strict increase of the running
/// total is counted.
#[derive(Debug)]
struct CodexUsage {
    model: String,
    prev_total: f64,
}

impl Default for CodexUsage {
    fn default() -> Self {
        Self {
            model: "codex".to_string(),
            prev_total: 0.0,
        }
    }
}

impl UsageFold for CodexUsage {
    fn fold(&mut self, entry: &serde_json::Map<String, Value>) -> Option<TokenUsage> {
        let entry_type = entry.get("type").and_then(Value::as_str);
        if entry_type == Some("turn_context") {
            let model = entry
                .get("payload")
                .and_then(Value::as_object)
                .and_then(|payload| payload.get("model"))
                .and_then(Value::as_str)
                .filter(|model| !model.is_empty());
            if let Some(model) = model {
                self.model = model.to_string();
            }
            return None;
        }
        if entry_type != Some("event_msg") {
            return None;
        }
        let Some(payload) = entry.get("payload").and_then(Value::as_object) else {
            return None;
        };
        if payload.get("type").and_then(Value::as_str) != Some("token_count") {
            return None;
        }
        let Some(info) = payload.get("info").and_then(Value::as_object) else {
            return None;
        };
        let total = info
            .get("total_token_usage")
            .and_then(Value::as_object)
            .map(|usage| num(usage.get("total_tokens")))
            .unwrap_or(0.0);
        if total <= self.prev_total {
            return None; // duplicate / non-progressing report
        }
        self.prev_total = total;
        let Some(date) = date_of(entry) else { return None };
        let Some(last) = info.get("last_token_usage").and_then(Value::as_object) else {
            return None;
        };
        let cache_read = num(last.get("cached_input_tokens"));
        Some(TokenUsage {
            date,
            model: self.model.clone(),
            // `input_tokens` already includes whatever came out of the cache.
            input: (num(last.get("input_tokens")) - cache_read).max(0.0),
            output: num(last.get("output_tokens")),
            cache_read,
            cache_write: 0.0,
        })
    }
}

#[cfg(test)]
mod tests;
