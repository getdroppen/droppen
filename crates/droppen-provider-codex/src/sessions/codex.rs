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
use std::sync::LazyLock;
use std::time::{Duration, SystemTime};

use futures_util::future::BoxFuture;
use serde_json::Value;

use droppen_sessions::children::{ReadMarksExt, SessionChild, SessionChildKind, SessionChildStatus, SpawnOrderExt};
use droppen_sessions::compressed;
use super::codex_claims::{Claims, Verdict};
use super::codex_tools::{CodexTools, Context};
use droppen_instance::paths::Paths;
use droppen_base::time::{iso8601, mtime_ms, now_ms};
use droppen_sessions::context::ContextUsage;
use droppen_sessions::item_log::ItemLog;
use droppen_sessions::mentions::{FileCitation, Mentions};
use droppen_sessions::resume::{Resumable, ResumableLines, Resumed};
use droppen_sessions::sources::{TokenUsage, UsageFile, UsageFold};
use droppen_sessions::util::{
    date_of, is_jsonl, make_item, num, read_head_lines, read_tail_lines, title_line, try_parse, FileCache, ItemKind, Role,
    TranscriptItem,
};
use droppen_sessions::{owned_sessions, CliChoice, SessionActivity, SessionScope, SessionStatus, SessionSummary, Source};
use droppen_http::openapi_ext::Nullable;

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

    /// Discover the newest `state_<N>.sqlite` under `~/.codex`.
    ///
    /// Returns:
    /// * `Ok(None)` when `~/.codex` does not exist or has no `state_*` file;
    /// * `Ok(Some(path))` for the highest-versioned `state_<N>.sqlite`;
    /// * `Err(reason)` if `~/.codex` cannot be read or contains an unrecognized
    ///   `state_*` database file whose schema/name cannot be safely assumed empty.
    pub(crate) fn latest_state_db(&self) -> Result<Option<PathBuf>, String> {
        let entries = match std::fs::read_dir(&self.0) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(format!("cannot read codex directory {}: {error}", self.0.display()));
            }
        };
        let mut best: Option<(u32, PathBuf)> = None;
        let mut unrecognized_state_file: Option<String> = None;
        for entry in entries {
            let entry = entry.map_err(|error| {
                format!("cannot inspect entry in codex directory {}: {error}", self.0.display())
            })?;
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if !name_str.starts_with("state_") {
                continue;
            }
            // Ignore SQLite sidecar files (`-wal`, `-shm`, `-journal`).
            if name_str.ends_with("-wal") || name_str.ends_with("-shm") || name_str.ends_with("-journal") {
                continue;
            }
            if let Some(version) = name_str
                .strip_prefix("state_")
                .and_then(|rest| rest.strip_suffix(".sqlite"))
                .and_then(|digits| digits.parse::<u32>().ok())
            {
                if best.as_ref().is_none_or(|(best_v, _)| version > *best_v) {
                    best = Some((version, entry.path()));
                }
            } else if unrecognized_state_file.is_none() {
                unrecognized_state_file = Some(name_str.to_string());
            }
        }
        if let Some((_, path)) = best {
            return Ok(Some(path));
        }
        if let Some(other) = unrecognized_state_file {
            return Err(format!("unrecognized codex state database file: {other}"));
        }
        Ok(None)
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
/// The first `session_meta` line can exceed 100 KiB (embedded base instructions).
const HEAD_BYTES: usize = 512 * 1024;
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

/// Apply the inferred status to a freshly built summary.
async fn with_codex_status(mut summary: SessionSummary, updated_ms: i64) -> SessionSummary {
    summary.status = codex_status(Path::new(&summary.file_path), updated_ms).await;
    summary
}

/// What one rollout file says about itself, cached by mtime and size.
///
/// `Serialize`/`Deserialize` because this is the payload
/// [`droppen_sessions::index`] stores: what survives a restart is this struct, not the
/// `SessionSummary` built from it, because the summary also carries a thread
/// name and an ownership verdict that come from elsewhere and can change while
/// the rollout file does not move at all.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct FileMeta {
    id: String,
    file_path: PathBuf,
    cwd: Option<String>,
    title_fallback: Option<String>,
    updated_ms: i64,
    updated_at: String,
    created_at: String,
    size_bytes: u64,
}

/// How many rollout files the in-memory tier holds before it is emptied.
///
/// The same unbounded-growth fix, and the same reasoning, as `claude.rs`'s cap
/// of the same name: nothing ever dropped the entry for a rollout
/// that had been deleted, and a clear now costs a `stat` and an index lookup
/// rather than a re-read of a 512 KiB head.
const CACHE_MAX: usize = 2048;

/// The near tier: what this process has already read, keyed by rollout path.
/// Behind it is [`droppen_sessions::index`], which remembers the same thing across a
/// restart.
static META_CACHE: LazyLock<FileCache<FileMeta>> = LazyLock::new(|| FileCache::new(CACHE_MAX));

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

/// Every `*.jsonl` under `dir`, however deeply nested, and every `*.jsonl.zst`
/// Codex compressed one to: each rollout once, by its file name and its plain
/// path, whichever form is on disk (both are, for a moment, while one replaces
/// the other).
///
/// Codex files rollouts under `sessions/YYYY/MM/DD`, and the depth is its
/// business, not ours. Iterative rather than recursive: an `async fn` that calls
/// itself needs boxing, and a worklist says the same thing with less ceremony.
async fn collect_session_files(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut out: Vec<(String, PathBuf)> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut pending: Vec<PathBuf> = vec![dir.to_path_buf()];
    while let Some(current) = pending.pop() {
        let Ok(mut entries) = tokio::fs::read_dir(&current).await else {
            continue;
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let Ok(kind) = entry.file_type().await else { continue };
            let name = entry.file_name().to_string_lossy().into_owned();
            if kind.is_dir() {
                pending.push(entry.path());
            } else if kind.is_file() && (name.ends_with(".jsonl") || compressed::is_compressed(Path::new(&name))) {
                let plain = compressed::plain_path(&entry.path());
                if seen.insert(plain.clone()) {
                    out.push((name, plain));
                }
            }
        }
    }
    out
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

/// Read a rollout file's head for its working directory and a fallback title.
///
/// `file_path` is the rollout's plain path, in whichever form it is on disk: a
/// compressed one's head is decoded. Both tiers key it by that path, the length
/// of its text and its mtime, which a change of form leaves as they were.
async fn file_meta(file_path: &Path, id: &str) -> std::io::Result<FileMeta> {
    let (found, metadata) = compressed::locate(file_path).await?;
    let mtime = mtime_ms(&metadata);
    let size = compressed::content_len(&found, &metadata).await;
    let mark = droppen_sessions::index::Watermark {
        path: file_path,
        size_bytes: size,
        mtime_ms: mtime,
    };
    if let Some(meta) = META_CACHE.get(file_path, mtime, size) {
        // Size too, so this tier and the durable one agree on what "unchanged"
        // means.
        return Ok(meta);
    }

    // What a previous boot read out of this exact file. A rollout's head can be
    // half a megabyte — the `session_meta` line alone carries the base
    // instructions — so this is the read worth not repeating.
    let index = droppen_sessions::index::current();
    if let Some(meta) = index.as_ref().and_then(|index| index.summary::<FileMeta>(Source::Codex, id, mark)) {
        META_CACHE.put(file_path, mtime, size, meta.clone());
        return Ok(meta);
    }

    let mut cwd: Option<String> = None;
    let mut title_fallback: Option<String> = None;
    let mut created_at: Option<String> = None;
    for line in read_head_lines(file_path, HEAD_BYTES).await? {
        let Some(entry) = try_parse(&line) else { continue };
        // Read before the payload gate below: the rollout's opening entries are
        // what date it, whether or not they carry a payload we care about.
        if created_at.is_none() {
            created_at = entry
                .get("timestamp")
                .and_then(Value::as_str)
                .filter(|stamp| !stamp.is_empty())
                .map(str::to_owned);
        }
        let Some(payload) = entry.get("payload").and_then(Value::as_object) else {
            continue;
        };
        match entry.get("type").and_then(Value::as_str) {
            Some("session_meta") => {
                if let Some(value) = payload.get("cwd").and_then(Value::as_str) {
                    cwd = Some(value.to_string());
                }
            }
            Some("response_item")
                if payload.get("type").and_then(Value::as_str) == Some("message") && payload.get("role").and_then(Value::as_str) == Some("user") =>
            {
                let parts = payload.get("content").and_then(Value::as_array).cloned().unwrap_or_default();
                for part in parts {
                    let Some(text) = part.get("text").and_then(Value::as_str) else {
                        continue;
                    };
                    if !text.trim().is_empty() && !is_wrapper_text(text) {
                        title_fallback = Some(text.to_string());
                        break;
                    }
                }
            }
            _ => {}
        }
        if cwd.is_some() && title_fallback.is_some() {
            break;
        }
    }

    let meta = FileMeta {
        id: id.to_string(),
        file_path: file_path.to_path_buf(),
        cwd,
        title_fallback,
        updated_ms: mtime as i64,
        updated_at: metadata.modified().map(iso8601).unwrap_or_default(),
        created_at: created_at.unwrap_or_else(|| metadata.created().or_else(|_| metadata.modified()).map(iso8601).unwrap_or_default()),
        size_bytes: size,
    };
    META_CACHE.put(file_path, mtime, size, meta.clone());
    if let Some(index) = index {
        index.remember_summary(Source::Codex, id, mark, &meta);
    }
    Ok(meta)
}

impl CodexHome {
    /// Thread names from the optional `session_index.jsonl`.
    async fn thread_names(&self) -> HashMap<String, String> {
        let mut names = HashMap::new();
        // The index is optional; without it sessions fall back to their first message.
        let Ok(raw) = tokio::fs::read_to_string(self.session_index()).await else {
            return names;
        };
        for line in raw.split('\n') {
            let Some(entry) = try_parse(line) else { continue };
            let (Some(id), Some(name)) = (entry.get("id").and_then(Value::as_str), entry.get("thread_name").and_then(Value::as_str)) else {
                continue;
            };
            names.insert(id.to_string(), name.to_string());
        }
        names
    }
}

/// One visible row of the `threads` table.
#[derive(Debug, Clone)]
struct ThreadRow {
    id: String,
    title: Option<String>,
    first_user_message: Option<String>,
    cwd: Option<String>,
    git_branch: Option<String>,
    updated_at: i64,
    updated_at_ms: Option<i64>,
    rollout_path: String,
    created_at: i64,
}

/// The columns and the visibility filter both queries share.
///
/// `source NOT LIKE '{%'` is Codex's own way of marking a subagent thread: its
/// `source` column holds a JSON blob for those and a plain word otherwise.
const THREAD_COLUMNS: &str =
    "SELECT id, title, first_user_message, cwd, git_branch, updated_at, updated_at_ms, rollout_path, created_at FROM threads";

fn read_thread_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ThreadRow> {
    Ok(ThreadRow {
        id: row.get::<_, Option<String>>(0)?.unwrap_or_default(),
        title: row.get(1)?,
        first_user_message: row.get(2)?,
        cwd: row.get(3)?,
        git_branch: row.get(4)?,
        updated_at: row.get::<_, Option<i64>>(5)?.unwrap_or(0),
        updated_at_ms: row.get(6)?,
        rollout_path: row.get::<_, Option<String>>(7)?.unwrap_or_default(),
        created_at: row.get::<_, Option<i64>>(8)?.unwrap_or(0),
    })
}

/// Open the state database read-only with a short busy timeout so transient
/// Codex writes do not immediately fail reads.
pub(crate) fn open_state_db_strict(db: &Path) -> Result<rusqlite::Connection, String> {
    let conn = rusqlite::Connection::open_with_flags(
        db,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|error| format!("cannot open codex state db {}: {error}", db.display()))?;
    let _ = conn.busy_timeout(Duration::from_millis(500));
    Ok(conn)
}

/// Open the state database read-only, or `None` when there is not one.
pub(crate) fn open_state_db(db: &Path) -> Option<rusqlite::Connection> {
    open_state_db_strict(db).ok()
}

/// Every visible thread, newest first, or `None` when the database is missing or
/// incompatible — which is the signal for the caller to fall back to scanning.
///
/// A row that will not convert is dropped rather than failing the whole query:
/// one odd row should cost one session, not the entire preferred discovery path.
fn list_from_state_db(db: &Path) -> Option<Vec<ThreadRow>> {
    let connection = open_state_db(db)?;
    let mut statement = connection
        .prepare(&format!(
            "{THREAD_COLUMNS} WHERE archived = 0 AND source NOT LIKE '{{%' ORDER BY updated_at DESC"
        ))
        .ok()?;
    let rows = statement.query_map([], read_thread_row).ok()?;
    Some(rows.filter_map(Result::ok).collect())
}

fn list_archived_from_state_db(db: &Path) -> Option<Vec<ThreadRow>> {
    let connection = open_state_db(db)?;
    let mut statement = connection
        .prepare(&format!(
            "{THREAD_COLUMNS} WHERE archived != 0 AND source NOT LIKE '{{%' ORDER BY updated_at DESC"
        ))
        .ok()?;
    let rows = statement.query_map([], read_thread_row).ok()?;
    Some(rows.filter_map(Result::ok).collect())
}

/// `None` means the database is unavailable (fall back to scanning); `Some(None)`
/// means the thread exists but must stay hidden, or is simply unknown.
fn query_thread_row(db: &Path, id: &str) -> Option<Option<ThreadRow>> {
    let connection = open_state_db(db)?;
    let mut statement = connection
        .prepare(&format!("{THREAD_COLUMNS} WHERE id = ? AND archived = 0 AND source NOT LIKE '{{%'"))
        .ok()?;
    match statement.query_row([id], read_thread_row) {
        Ok(row) => Some(Some(row)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Some(None),
        Err(_) => None,
    }
}

/// `Some(true)` when `id` has a row in Codex's state DB with `archived != 0`,
/// `Some(false)` when the DB is readable and the thread is not archived, and
/// `None` when the DB is unavailable (fall back to scanning `archived_sessions`).
fn query_thread_archived(db: &Path, id: &str) -> Option<bool> {
    let connection = open_state_db(db)?;
    let mut statement = connection.prepare("SELECT archived FROM threads WHERE id = ? LIMIT 1").ok()?;
    match statement.query_row([id], |row| row.get::<_, i64>(0)) {
        Ok(archived) => Some(archived != 0),
        Err(rusqlite::Error::QueryReturnedNoRows) => Some(false),
        Err(_) => None,
    }
}

/// Query the rollout path recorded for thread `id` in Codex's state DB
/// (active, archived, or subagent). Returns `Some(Some(path))` when a row with
/// a non-empty `rollout_path` exists, `Some(None)` when the DB is readable and
/// no such row exists, and `None` when the DB cannot be opened or queried.
fn query_thread_rollout_path(db: &Path, id: &str) -> Option<Option<String>> {
    let connection = open_state_db(db)?;
    let mut statement = connection.prepare("SELECT rollout_path FROM threads WHERE id = ? LIMIT 1").ok()?;
    match statement.query_row([id], |row| row.get::<_, Option<String>>(0)) {
        Ok(path) => Some(path.filter(|p| !p.is_empty())),
        Err(rusqlite::Error::QueryReturnedNoRows) => Some(None),
        Err(_) => None,
    }
}

/// Three-state recursive probe of a Codex rollout directory (`sessions/` or
/// `archived_sessions/`) for thread `id`.
///
/// Any non-`NotFound` I/O error while reading or traversing a directory sets
/// [`droppen_sessions::DiskPresence::Error`] unless the rollout file is found
/// elsewhere, so boot-time orphan pruning treats errors conservatively as
/// present.
async fn probe_codex_dir(dir: &Path, id: &str) -> droppen_sessions::DiskPresence {
    let mut pending: Vec<PathBuf> = vec![dir.to_path_buf()];
    let mut had_error = false;
    while let Some(current) = pending.pop() {
        let mut entries = match tokio::fs::read_dir(&current).await {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                tracing::warn!(
                    path = %current.display(),
                    session = %id,
                    %error,
                    "failed to read Codex rollout directory; treating transcript as present"
                );
                had_error = true;
                continue;
            }
        };
        loop {
            match entries.next_entry().await {
                Ok(Some(entry)) => {
                    let kind = match entry.file_type().await {
                        Ok(kind) => kind,
                        Err(error) => {
                            tracing::warn!(
                                path = %entry.path().display(),
                                session = %id,
                                %error,
                                "failed to inspect Codex rollout entry; treating transcript as present"
                            );
                            had_error = true;
                            continue;
                        }
                    };
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if kind.is_dir() {
                        pending.push(entry.path());
                    } else if (kind.is_file() || kind.is_symlink())
                        && (name.ends_with(".jsonl") || compressed::is_compressed(Path::new(&name)))
                        && id_from_file_name(&name).as_deref() == Some(id)
                    {
                        return droppen_sessions::DiskPresence::Present;
                    }
                }
                Ok(None) => break,
                Err(error) => {
                    tracing::warn!(
                        path = %current.display(),
                        session = %id,
                        %error,
                        "failed while iterating Codex rollout directory; treating transcript as present"
                    );
                    had_error = true;
                    break;
                }
            }
        }
    }
    if had_error {
        droppen_sessions::DiskPresence::Error
    } else {
        droppen_sessions::DiskPresence::Missing
    }
}

/// Three-state disk presence probe for a Codex thread across `state_5.sqlite`,
/// `~/.codex/sessions`, and `~/.codex/archived_sessions`.
async fn codex_disk_presence(paths: &Paths, id: &str) -> droppen_sessions::DiskPresence {
    if !droppen_sessions::reference::is_path_segment_id(id) {
        return droppen_sessions::DiskPresence::Missing;
    }
    let mut db_error = false;
    let owned_id = id.to_string();
    if let Some(Some(rollout_path)) = CodexHome::of(paths)
        .on_state_db(move |db| query_thread_rollout_path(db, &owned_id))
        .await
        .flatten()
    {
        match compressed::locate(Path::new(&rollout_path)).await {
            Ok(_) => return droppen_sessions::DiskPresence::Present,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                tracing::warn!(
                    path = %rollout_path,
                    session = %id,
                    %error,
                    "failed to stat Codex rollout path from state DB; treating transcript as present"
                );
                db_error = true;
            }
        }
    }
    let active = probe_codex_dir(&paths.codex_sessions(), id).await;
    if active == droppen_sessions::DiskPresence::Present {
        return droppen_sessions::DiskPresence::Present;
    }
    let archived = probe_codex_dir(&paths.codex_dir().join("archived_sessions"), id).await;
    let combined = active.or(archived);
    if db_error {
        combined.or(droppen_sessions::DiskPresence::Error)
    } else {
        combined
    }
}

async fn is_codex_archived(paths: &Paths, id: &str) -> bool {
    if id.is_empty() || id.contains('/') || id.contains('\\') || id.contains("..") {
        return false;
    }
    let owned_id = id.to_string();
    if let Some(archived) = CodexHome::of(paths)
        .on_state_db(move |db| query_thread_archived(db, &owned_id))
        .await
        .flatten()
    {
        return archived;
    }
    let archived_dir = paths.codex_dir().join("archived_sessions");
    if !tokio::fs::try_exists(&archived_dir).await.unwrap_or(false) {
        return false;
    }
    collect_session_files(&archived_dir)
        .await
        .iter()
        .any(|(name, _)| id_from_file_name(name).as_deref() == Some(id))
}

/// A delegated subagent thread: a row of Codex's `thread_spawn_edges`, joined
/// to the thread it names.
///
/// The edge table is the parent link Codex itself keeps. A thread whose
/// `source` says subagent but which has no edge — Codex's own guardian review,
/// which no conversation delegated — is not one of these, and stays hidden.
#[derive(Debug, Clone)]
struct SpawnedThread {
    id: String,
    parent_id: String,
    /// The name Codex gave it (`agent_nickname`), or its title.
    name: String,
    /// What it was spawned as (`agent_role`), when Codex says.
    role: Option<String>,
    rollout_path: String,
    updated_ms: i64,
}

/// The parent of every delegated subagent thread, or nothing without the
/// tables: an older Codex, or no Codex at all.
fn spawned_threads_from_state_db(db: &Path) -> Option<Vec<SpawnedThread>> {
    let connection = open_state_db(db)?;
    let mut statement = connection
        .prepare(
            "SELECT t.id, e.parent_thread_id, t.agent_nickname, t.agent_role, t.title, t.rollout_path, t.updated_at, t.updated_at_ms \
             FROM thread_spawn_edges e JOIN threads t ON t.id = e.child_thread_id WHERE t.archived = 0",
        )
        .ok()?;
    let rows = statement
        .query_map([], |row| {
            let nickname: Option<String> = row.get(2)?;
            let title: Option<String> = row.get(4)?;
            let updated_at: i64 = row.get::<_, Option<i64>>(6)?.unwrap_or(0);
            Ok(SpawnedThread {
                id: row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                parent_id: row.get(1)?,
                name: nickname
                    .filter(|name| !name.trim().is_empty())
                    .or_else(|| title.map(|title| title_line(&title)))
                    .unwrap_or_else(|| "subagent".to_string()),
                role: row.get(3)?,
                rollout_path: row.get::<_, Option<String>>(5)?.unwrap_or_default(),
                updated_ms: row.get::<_, Option<i64>>(7)?.unwrap_or(updated_at * 1000),
            })
        })
        .ok()?;
    Some(rows.filter_map(Result::ok).filter(|thread| !thread.id.is_empty()).collect())
}

/// Every delegated subagent thread Codex knows of.
async fn spawned_threads(paths: &Paths) -> Vec<SpawnedThread> {
    CodexHome::of(paths).on_state_db(spawned_threads_from_state_db).await.flatten().unwrap_or_default()
}

/// Whether each subagent rollout's last turn failed, by the file and its
/// mtime and size: the list asks of every subagent thread on every pass, and a
/// rollout Codex compressed would otherwise be decoded whole each time to
/// answer what a file that does not change says. Backed by
/// [`droppen_sessions::index`] so the first relist after a boot does not have
/// to decode every compressed subagent rollout again either.
static FAILED: LazyLock<FileCache<bool>> = LazyLock::new(|| FileCache::new(CACHE_MAX));

/// How a subagent thread is doing: whether it is still working, and whether
/// its last turn ended in an error or was aborted.
async fn spawned_thread_state(thread: &SpawnedThread) -> (bool, bool) {
    let path = Path::new(&thread.rollout_path);
    let failed = match compressed::locate(path).await {
        Ok((found, metadata)) => {
            let (mtime, len) = (mtime_ms(&metadata), metadata.len());
            if let Some(failed) = FAILED.get(&found, mtime, len) {
                failed
            } else {
                let index = droppen_sessions::index::current();
                let key = format!("subagent-failed:{}", thread.id);
                let mark = droppen_sessions::index::Watermark {
                    path: &found,
                    size_bytes: len,
                    mtime_ms: mtime,
                };
                if let Some(failed) = index.as_ref().and_then(|idx| idx.summary::<bool>(Source::Codex, &key, mark)) {
                    FAILED.put(&found, mtime, len, failed);
                    failed
                } else {
                    let failed = last_turn_failed(path).await;
                    FAILED.put(&found, mtime, len, failed);
                    if let Some(idx) = &index {
                        idx.remember_summary(Source::Codex, &key, mark, &failed);
                    }
                    failed
                }
            }
        }
        Err(_) => false,
    };
    // `codex_status` reads past an `error` to the message before it, which
    // says a turn is in flight; the error is what ended that turn.
    let working = !failed && codex_status(path, thread.updated_ms).await == SessionStatus::Running;
    (working, failed)
}

/// Whether the last turn in the rollout at `path` ended in an error or was
/// aborted, read off its tail.
async fn last_turn_failed(path: &Path) -> bool {
    match read_tail_lines(path, TAIL_BYTES).await {
        Ok(lines) => lines
            .iter()
            .rev()
            .filter_map(|line| try_parse(line))
            .filter(|entry| entry.get("type").and_then(Value::as_str) == Some("event_msg"))
            .find_map(
                |entry| match entry.get("payload").and_then(|payload| payload.get("type")).and_then(Value::as_str) {
                    Some("error" | "turn_aborted") => Some(true),
                    Some("task_complete" | "task_started" | "agent_message" | "user_message") => Some(false),
                    _ => None,
                },
            )
            .unwrap_or(false),
        Err(_) => false,
    }
}

/// Strict subagent thread query used by idle-exit guards (fail-closed).
///
/// Only missing state DB files or missing `thread_spawn_edges` / `threads`
/// tables (older Codex builds without subagent delegation) return `Ok(vec![])`.
/// Any open error, busy/corrupt DB error, schema change, or row conversion
/// failure returns `Err` so the caller fails closed and keeps the resident alive.
fn spawned_threads_strict_from_home(home: &CodexHome) -> Result<Vec<SpawnedThread>, String> {
    let Some(db) = home.latest_state_db()? else {
        return Ok(Vec::new());
    };
    let connection = open_state_db_strict(&db)?;
    let mut statement = match connection.prepare(
        "SELECT t.id, e.parent_thread_id, t.agent_nickname, t.agent_role, t.title, t.rollout_path, t.updated_at, t.updated_at_ms \
         FROM thread_spawn_edges e JOIN threads t ON t.id = e.child_thread_id WHERE t.archived = 0",
    ) {
        Ok(stmt) => stmt,
        Err(error) => {
            let msg = error.to_string();
            if msg.contains("no such table: thread_spawn_edges") || msg.contains("no such table: threads") {
                return Ok(Vec::new());
            }
            return Err(format!("codex subagent query prepare failed on {}: {error}", db.display()));
        }
    };
    let rows = statement
        .query_map([], |row| {
            let nickname: Option<String> = row.get(2)?;
            let title: Option<String> = row.get(4)?;
            let updated_at: i64 = row.get::<_, Option<i64>>(6)?.unwrap_or(0);
            Ok(SpawnedThread {
                id: row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                parent_id: row.get(1)?,
                name: nickname
                    .filter(|name| !name.trim().is_empty())
                    .or_else(|| title.map(|title| title_line(&title)))
                    .unwrap_or_else(|| "subagent".to_string()),
                role: row.get(3)?,
                rollout_path: row.get::<_, Option<String>>(5)?.unwrap_or_default(),
                updated_ms: row.get::<_, Option<i64>>(7)?.unwrap_or(updated_at * 1000),
            })
        })
        .map_err(|error| format!("codex subagent query failed on {}: {error}", db.display()))?;
    let mut out = Vec::new();
    for row in rows {
        let thread = row.map_err(|error| {
            format!("codex subagent row conversion failed on {}: {error}", db.display())
        })?;
        if !thread.id.is_empty() {
            out.push(thread);
        }
    }
    Ok(out)
}

/// Whether `parent_id` currently has any live delegated subagent thread
/// (recursively up to depth 8) whose rollout is still running.
///
/// Returns a three-state result:
/// * `Ok(false)`: confirmed no active delegated subagent threads (or no state DB / subagent tables).
/// * `Ok(true)`: at least one descendant subagent thread up to depth 8 is still working.
/// * `Err(reason)`: state DB read, schema, or row conversion failed — callers MUST fail closed.
pub(crate) async fn has_active_subagent_threads(paths: &Paths, parent_id: &str) -> Result<bool, String> {
    let home = CodexHome::of(paths);
    let spawned = tokio::task::spawn_blocking(move || spawned_threads_strict_from_home(&home))
        .await
        .map_err(|error| format!("codex subagent query task panicked: {error}"))??;
    if spawned.is_empty() {
        return Ok(false);
    }
    let mut by_parent: HashMap<&str, Vec<&SpawnedThread>> = HashMap::new();
    for thread in &spawned {
        by_parent.entry(thread.parent_id.as_str()).or_default().push(thread);
    }
    let mut stack: Vec<(&str, usize)> = vec![(parent_id, 0)];
    let mut visited: std::collections::HashSet<&str> = std::collections::HashSet::new();
    visited.insert(parent_id);
    while let Some((current, depth)) = stack.pop() {
        if depth >= 8 {
            continue;
        }
        let Some(children) = by_parent.get(current) else {
            continue;
        };
        for child in children {
            if !visited.insert(child.id.as_str()) {
                continue;
            }
            let (working, _failed) = spawned_thread_state(child).await;
            if working {
                return Ok(true);
            }
            stack.push((child.id.as_str(), depth + 1));
        }
    }
    Ok(false)
}

/// Codex children of `parent`, nested; `depth` guards against a cycle in a
/// damaged edge table.
async fn codex_children(
    parent: &str,
    by_parent: &HashMap<&str, Vec<&SpawnedThread>>,
    marks: &BTreeMap<String, String>,
    parent_read: Option<&str>,
    depth: usize,
) -> Vec<SessionChild> {
    let Some(threads) = by_parent.get(parent).filter(|_| depth < 8) else {
        return Vec::new();
    };
    let mut children = Vec::with_capacity(threads.len());
    for thread in threads {
        let (working, failed) = spawned_thread_state(thread).await;
        let status = match (working, failed) {
            (true, _) => SessionChildStatus::Working,
            (false, true) => SessionChildStatus::Failed,
            (false, false) => SessionChildStatus::Done,
        };
        let updated_at = iso8601(SystemTime::UNIX_EPOCH + Duration::from_millis(thread.updated_ms.max(0) as u64));
        let own = marks.read_at(Source::Codex, &thread.id);
        let read = own.max(parent_read);
        let grandchildren = Box::pin(codex_children(&thread.id, by_parent, marks, read, depth + 1)).await;
        children.push(SessionChild {
            id: thread.id.clone(),
            kind: SessionChildKind::Thread,
            name: thread.name.clone(),
            role: Nullable(thread.role.clone()),
            status,
            unread: status.is_unread(&updated_at, own, parent_read),
            updated_at,
            children: grandchildren,
        });
    }
    children.sort_by_spawn();
    children
}

/// The delegated subagent thread `id`, when it is one: the thread row, and
/// the thread that spawned it.
fn query_spawned_thread_row(db: &Path, id: &str) -> Option<(ThreadRow, String)> {
    let connection = open_state_db(db)?;
    let mut statement = connection
        .prepare(
            // The columns of [`THREAD_COLUMNS`], in its order, so
            // [`read_thread_row`] reads them; the parent is the tenth. Titled
            // by its nickname, as its row under the parent is: Codex leaves a
            // subagent's own title empty.
            "SELECT t.id, COALESCE(NULLIF(t.agent_nickname, ''), t.title), t.first_user_message, t.cwd, t.git_branch, t.updated_at, t.updated_at_ms, t.rollout_path, t.created_at, \
             e.parent_thread_id FROM threads t JOIN thread_spawn_edges e ON e.child_thread_id = t.id WHERE t.id = ? AND t.archived = 0",
        )
        .ok()?;
    statement
        .query_row([id], |row| Ok((read_thread_row(row)?, row.get::<_, String>(9)?)))
        .ok()
}

impl CodexHome {
    /// Run a state-database query off the async runtime's worker threads.
    ///
    /// SQLite is a blocking API, and a cold page cache on a large index is long
    /// enough to matter to every other request in flight.
    async fn on_state_db<T: Send + 'static>(&self, query: impl FnOnce(&Path) -> T + Send + 'static) -> Option<T> {
        let db = self.state_db();
        tokio::task::spawn_blocking(move || query(&db)).await.ok()
    }
}

/// Build a list row from a thread row and the length of its rollout's text
/// ([`rollout_len`]), returning the update instant separately so status
/// inference does not have to parse the timestamp back.
fn row_to_summary(row: &ThreadRow, size_bytes: u64) -> (SessionSummary, i64) {
    let updated_ms = row.updated_at_ms.unwrap_or(row.updated_at * 1000);
    // A row with no start recorded is dated by its last activity rather than by
    // the epoch, which would sort it below every real session forever.
    let created_ms = if row.created_at > 0 { row.created_at * 1000 } else { updated_ms };
    let title = row
        .title
        .as_deref()
        .filter(|t| !t.is_empty())
        .or(row.first_user_message.as_deref().filter(|t| !t.is_empty()))
        .unwrap_or("(untitled)");
    let summary = SessionSummary {
        pinned: false,
        id: row.id.clone(),
        source: Source::Codex,
        // The pessimistic default; `apply_ownership` promotes the ids this
        // instance has a record of creating and drops the ones another instance
        // claimed. Getting this wrong in the other direction would let two
        // servers drive one thread.
        scope: SessionScope::External,
        // Named by the same pass, which is the only one holding a `Paths`.
        server: String::new(),
        title: title_line(title),
        cwd: Nullable(row.cwd.clone().filter(|c| !c.is_empty())),
        repo_key: Nullable(None),
        git_branch: Nullable(row.git_branch.clone()),
        updated_at: iso8601(std::time::UNIX_EPOCH + std::time::Duration::from_millis(updated_ms.max(0) as u64)),
        created_at: iso8601(std::time::UNIX_EPOCH + std::time::Duration::from_millis(created_ms.max(0) as u64)),
        size_bytes,
        // The plain file the row names, in whichever form it is on disk: the
        // readers find the form, and a change of form is not a new file.
        file_path: row.rollout_path.clone(),
        status: SessionStatus::Idle,
        activity: SessionActivity::Idle,
        resident: Nullable(None),
        claude_root: None,
        acp_agent: None,
        agent_name: None,
        account_id: None,
        // All filled in by `droppen_sessions::attention::apply`, once per changed file.
        attention_at: Nullable(None),
        unread: false,
        unread_count: 0,
        // Never set for codex: it runs with approvals off and every interactive
        // request the app server makes is refused (`crate::app_server`), so a
        // codex thread has no way to stop and ask.
        asking: false,
        children: Vec::new(),
        parent_id: Nullable(None),
    };
    (summary, updated_ms)
}

/// Build a list row from a scanned rollout file.
fn meta_to_summary(meta: &FileMeta, names: &HashMap<String, String>) -> SessionSummary {
    let title = names
        .get(&meta.id)
        .map(String::as_str)
        .or(meta.title_fallback.as_deref())
        .unwrap_or("(untitled)");
    SessionSummary {
        id: meta.id.clone(),
        pinned: false,
        source: Source::Codex,
        scope: SessionScope::External,
        // Both settled by `apply_ownership`, as above.
        server: String::new(),
        title: title_line(title),
        cwd: Nullable(meta.cwd.clone()),
        repo_key: Nullable(None),
        git_branch: Nullable(None),
        updated_at: meta.updated_at.clone(),
        created_at: meta.created_at.clone(),
        size_bytes: meta.size_bytes,
        file_path: meta.file_path.to_string_lossy().into_owned(),
        status: SessionStatus::Idle,
        activity: SessionActivity::Idle,
        resident: Nullable(None),
        claude_root: None,
        acp_agent: None,
        agent_name: None,
        account_id: None,
        attention_at: Nullable(None),
        unread: false,
        unread_count: 0,
        asking: false,
        children: Vec::new(),
        parent_id: Nullable(None),
    }
}

/// The length of the text of the rollout a thread row names, or `None` when
/// it is gone in both its forms.
///
/// The row names the plain `.jsonl` for good: Codex updates it neither when it
/// compresses the file nor when it decompresses it again. So the file is found
/// by Codex's own rule ([`compressed::locate`]), and its size is its text's,
/// the same in either form.
async fn rollout_len(row: &ThreadRow) -> Option<u64> {
    let (file, metadata) = compressed::locate(Path::new(&row.rollout_path)).await.ok()?;
    Some(compressed::content_len(&file, &metadata).await)
}

/// Every visible Codex session, preferring the state database.
pub async fn list_codex_sessions(paths: &Paths) -> Vec<SessionSummary> {
    // Names the index that [`file_meta`] writes into; see
    // [`droppen_sessions::index::current`] for why it is not an argument.
    droppen_sessions::index::install(paths);
    let rows = CodexHome::of(paths).on_state_db(list_from_state_db).await.flatten();
    let mut summaries = match rows {
        Some(rows) => {
            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                // The rollout file is gone, in both its forms: there is
                // nothing to open, so the thread is not offered.
                let Some(size) = rollout_len(&row).await else {
                    continue;
                };
                let (summary, updated_ms) = row_to_summary(&row, size);
                out.push(with_codex_status(summary, updated_ms).await);
            }
            out
        }
        None => list_by_scanning(paths).await,
    };

    summaries.finish(paths, Claims::all(paths).await).await;
    summaries
}

/// Every archived Codex session still present on disk, preferring the state database.
pub async fn list_archived_codex_sessions(paths: &Paths) -> Vec<SessionSummary> {
    droppen_sessions::index::install(paths);
    let rows = CodexHome::of(paths).on_state_db(list_archived_from_state_db).await.flatten();
    let mut summaries = match rows {
        Some(rows) => {
            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                let Some(size) = rollout_len(&row).await else {
                    continue;
                };
                let (summary, updated_ms) = row_to_summary(&row, size);
                out.push(with_codex_status(summary, updated_ms).await);
            }
            out
        }
        None => list_archived_by_scanning(paths).await,
    };

    summaries.finish(paths, Claims::all(paths).await).await;
    summaries
}

/// Every thread id with a rollout file, or `None` when there is no corpus.
///
/// Scans both `~/.codex/sessions` and `~/.codex/archived_sessions`, and accepts
/// a rollout in either form: one Codex archived or compressed is not one that
/// is gone.
///
/// `None` and an empty set are different answers and the caller depends on it:
/// no `~/.codex/sessions` at all means codex has never run here, which is no
/// evidence that any particular thread is gone. See
/// [`super::codex_claims::prune`], the only caller.
pub(super) async fn rollout_ids(paths: &Paths) -> Option<HashSet<String>> {
    let sessions = paths.codex_sessions();
    if !tokio::fs::try_exists(&sessions).await.unwrap_or(false) {
        return None;
    }
    let archived = paths.codex_dir().join("archived_sessions");
    let mut ids: HashSet<String> = collect_session_files(&sessions)
        .await
        .iter()
        .filter_map(|(name, _)| id_from_file_name(name))
        .collect();
    if tokio::fs::try_exists(&archived).await.unwrap_or(false) {
        ids.extend(
            collect_session_files(&archived)
                .await
                .iter()
                .filter_map(|(name, _)| id_from_file_name(name)),
        );
    }
    Some(ids)
}

/// The overlays a listing and a single-row lookup both apply to Codex rows.
trait FinishExt {
    /// Apply the user's own title and the ownership verdict.
    ///
    /// `claims` is every claim on the machine for a listing, and just this
    /// thread's for a one-row lookup. Both paths drop a `Hidden` row rather than
    /// labelling it, so a thread another instance made cannot be opened by its id
    /// either.
    async fn finish(&mut self, paths: &Paths, claims: Claims);
}

impl FinishExt for Vec<SessionSummary> {
    async fn finish(&mut self, paths: &Paths, claims: Claims) {
        let titles = droppen_sessions::custom_titles(paths, Source::Codex).await;
        if !titles.is_empty() {
            for summary in self.iter_mut() {
                if let Some(custom) = titles.get(&summary.id) {
                    summary.title = custom.clone();
                }
            }
        }
        apply_ownership(paths, self, claims).await;
    }
}

/// Promote this instance's own threads, and drop the ones a sibling made.
///
/// Every user-visible codex row in the crate is built by this file, so this is
/// the one place the three-way verdict of [`super::codex_claims`] has to be
/// applied — the chat list, the global feed and the session count all flow from
/// [`list_codex_sessions`], and the detail view from [`find_codex_session`],
/// which runs [`FinishExt::finish`] on its single row so a hidden thread cannot
/// be opened by typing its URL.
///
/// Dropping rather than marking, for the rows another instance claimed: an
/// account-backed claude session lives in a root a sibling server cannot even
/// see, and this is what gives codex the same silence with one `~/.codex`.
///
/// One read of the registry per pass, not one per row.
async fn apply_ownership(paths: &Paths, summaries: &mut Vec<SessionSummary>, claims: Claims) {
    let owned = owned_sessions::read(paths).await;
    let me = paths.instance();
    let local = droppen_instance::identity::ServerId::local(paths);
    summaries.retain_mut(|summary| {
        // Named before the verdict, and for every row that survives it: a thread
        // this instance recorded says the server that recorded it, and the
        // user's own threads say the server they are reachable through. A thread
        // a *sibling* instance claimed is dropped below rather than labelled —
        // the list has never shown those, and this slice does not change that.
        summary.server = owned.server_of(Source::Codex, &summary.id).unwrap_or(&local).to_string();
        match claims.verdict(me, &summary.id, owned.contains(Source::Codex, &summary.id)) {
            Verdict::Owned => {
                summary.scope = SessionScope::Owned;
                true
            }
            // The user's own `codex` threads: browsable from every instance,
            // drivable from none.
            Verdict::External => true,
            Verdict::Hidden => false,
        }
    });
}

/// The fallback path: every rollout file under `~/.codex/sessions`.
async fn list_by_scanning(paths: &Paths) -> Vec<SessionSummary> {
    list_by_scanning_dir(paths, &paths.codex_sessions()).await
}

async fn list_archived_by_scanning(paths: &Paths) -> Vec<SessionSummary> {
    list_by_scanning_dir(paths, &paths.codex_dir().join("archived_sessions")).await
}

async fn list_by_scanning_dir(paths: &Paths, dir: &Path) -> Vec<SessionSummary> {
    let files = collect_session_files(dir).await;
    let names = CodexHome::of(paths).thread_names().await;
    let mut out = Vec::with_capacity(files.len());
    for (name, path) in files {
        let Some(id) = id_from_file_name(&name) else { continue };
        let Ok(meta) = file_meta(&path, &id).await else { continue };
        out.push(with_codex_status(meta_to_summary(&meta, &names), meta.updated_ms).await);
    }
    out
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

/// Locate a Codex thread's rollout file (plain path, matching how every
/// Codex reader names rollouts), whether active or archived, without exposing
/// threads owned by a sibling instance or mutating summary caches.
async fn find_codex_session_file_including_archived(paths: &Paths, id: &str) -> Option<PathBuf> {
    if !droppen_sessions::reference::is_path_segment_id(id) {
        return None;
    }
    let owned = owned_sessions::read(paths).await;
    let claims = Claims::just(paths, id).await;
    if claims.verdict(paths.instance(), id, owned.contains(Source::Codex, id)) == Verdict::Hidden {
        return None;
    }
    let owned_id = id.to_string();
    if let Some(Some(rollout_path)) = CodexHome::of(paths)
        .on_state_db(move |db| query_thread_rollout_path(db, &owned_id))
        .await
        .flatten()
    {
        let plain = compressed::plain_path(Path::new(&rollout_path));
        if compressed::locate(&plain).await.is_ok() {
            return Some(plain);
        }
    }
    for dir in [paths.codex_sessions(), paths.codex_dir().join("archived_sessions")] {
        let files = collect_session_files(&dir).await;
        if let Some((_, plain)) = files.into_iter().find(|(name, _)| id_from_file_name(name).as_deref() == Some(id)) {
            return Some(plain);
        }
    }
    None
}

/// Resolve one visible Codex session without listing the whole corpus.
pub async fn find_codex_session(paths: &Paths, id: &str) -> Option<SessionSummary> {
    if !droppen_sessions::reference::is_path_segment_id(id) {
        return None;
    }
    // After the id check, not before: an id that cannot name a thread is not a
    // reason to open a database.
    droppen_sessions::index::install(paths);
    let home = CodexHome::of(paths);

    let summary = match home.on_state_db({
        let id = id.to_string();
        move |db| query_thread_row(db, &id)
    })
    .await
    .flatten()
    {
        // Archived, a subagent thread, or unknown: stay hidden — unless it is a
        // thread a conversation delegated, which opens from its parent's tree.
        Some(None) => {
            let (row, parent_id) = home.on_state_db({
                let id = id.to_string();
                move |db| query_spawned_thread_row(db, &id)
            })
            .await
            .flatten()?;
            let size = rollout_len(&row).await?;
            let (mut summary, updated_ms) = row_to_summary(&row, size);
            summary.parent_id = Nullable(Some(parent_id));
            with_codex_status(summary, updated_ms).await
        }
        Some(Some(row)) => {
            let size = rollout_len(&row).await?;
            let (summary, updated_ms) = row_to_summary(&row, size);
            with_codex_status(summary, updated_ms).await
        }
        // The database is unavailable: fall back to scanning rollout files.
        None => {
            let files = collect_session_files(&paths.codex_sessions()).await;
            let (_, path) = files.into_iter().find(|(name, _)| id_from_file_name(name).as_deref() == Some(id))?;
            let meta = file_meta(&path, id).await.ok()?;
            let names = home.thread_names().await;
            with_codex_status(meta_to_summary(&meta, &names), meta.updated_ms).await
        }
    };

    // The list overlays user-set titles and ownership; a detail that disagreed
    // with the row the user clicked would read as a different session. A thread
    // another instance made is dropped by the ownership verdict, so it does not
    // resolve here either.
    let mut summaries = vec![summary];
    summaries.finish(paths, Claims::just(paths, id).await).await;
    summaries.pop()
}

/// The model/effort/permission a Codex session last ran with: its newest
/// `turn_context`, however far back ([`CliChoice::read_back`]). Codex writes
/// one only as a turn starts, and a turn's output can run to many MB.
///
/// Port of `codexChoice` in the former TypeScript server's `session-choice.ts`.
pub async fn read_codex_cli_choice(file_path: &Path) -> Option<CliChoice> {
    CliChoice::read_back(
        file_path,
        &["\"turn_context\""],
        |entry| {
            let payload = turn_payload(entry)?;
            let model = payload.get("model").and_then(Value::as_str).map(str::to_owned);
            let effort = payload.get("effort").and_then(Value::as_str).map(str::to_owned);
            (model.is_some() || effort.is_some()).then_some((model, effort))
        },
        |entry| {
            let payload = turn_payload(entry)?;
            Some(permission_of_turn(payload))
        },
    )
    .await
}

/// A `turn_context`'s payload, which is where one codex turn says how it ran.
fn turn_payload(entry: &serde_json::Map<String, Value>) -> Option<&serde_json::Map<String, Value>> {
    if entry.get("type").and_then(Value::as_str) != Some("turn_context") {
        return None;
    }
    entry.get("payload").and_then(Value::as_object)
}

/// The droppen permission mode a `turn_context` describes, if it describes one.
///
/// Codex records the effective policy per turn: `sandbox_policy` is the file
/// and network envelope, and droppen's modes are exactly those envelopes with
/// approvals never asked (every headless `codex exec` droppen starts asks
/// none). A turn that says anything else is not a run this server can claim a
/// mode for, and the caller settles on "unrecorded" rather than reaching for an
/// older turn.
///
/// `bypass-all` and `full-access` are the same envelope on the wire
/// (`danger-full-access`, approvals never), so a `bypass-all` run reads back as
/// `full-access`. Neither is broader than the other — both drop the sandbox and
/// every prompt — so the next message runs exactly as the last one did.
fn permission_of_turn(payload: &serde_json::Map<String, Value>) -> Option<String> {
    if payload.get("approval_policy").and_then(Value::as_str) != Some("never") {
        return None;
    }
    let sandbox = payload.get("sandbox_policy")?;
    let kind = sandbox.get("type").and_then(Value::as_str).or_else(|| sandbox.as_str())?;
    Some(
        match kind {
            "workspace-write" => "auto",
            "read-only" => "read-only",
            "danger-full-access" => "full-access",
            _ => return None,
        }
        .to_string(),
    )
}

/// Codex JSONL -> normalized transcript items.
///
/// Read as a stream rather than into memory: a long session's rollout runs to
/// hundreds of megabytes, and every line is independent — except for tool
/// calls, which [`CodexTools`] pairs with their outputs and, in code mode, with
/// the `item_completed` events that say what a cell actually ran.
pub async fn parse_codex_transcript(paths: &Paths, file_path: &Path) -> std::io::Result<Vec<TranscriptItem>> {
    let parsed = read_codex_transcript(paths, file_path).await?;
    Ok(parsed.items.into_iter().map(std::sync::Arc::unwrap_or_clone).collect())
}

/// [`parse_codex_transcript`], as shared items, with what a later parse goes
/// on from ([`Resumable::resume`]).
pub async fn read_codex_transcript(paths: &Paths, file_path: &Path) -> std::io::Result<Resumed> {
    let lines = ResumableLines::open(file_path).await?;
    run(paths, lines, CodexParse::new(file_path), ItemLog::new()).await
}

/// Extract a session id from a Codex rollout path (filename UUID or stem).
fn session_id_from_path(file_path: &Path) -> String {
    file_path
        .file_name()
        .and_then(|name| id_from_file_name(&name.to_string_lossy()))
        .or_else(|| file_path.file_stem().map(|stem| stem.to_string_lossy().into_owned()))
        .unwrap_or_default()
}

/// A parse of a Codex rollout under way: what reading one line needs to know
/// of the lines before it. A parse that goes on from this one takes it over
/// whole ([`Resumed::state`]).
#[derive(Default)]
struct CodexParse {
    /// The session's id, used to look up `chat_deliveries` rows.
    session_id: String,
    /// The calls waiting for their outputs, and the cell open.
    tools: CodexTools,
    /// The session's directory, from its `session_meta`.
    cwd: Option<String>,
    /// Whether this rollout belongs to an instant chat (`cwd == chats_cwd`).
    is_chat: bool,
    /// Lazily opened delivery store for chat file inlines and image fallbacks.
    deliveries: Option<droppen_sessions::chat_delivery::ChatDeliveries>,
    /// Snapshot of `deliveries.rows()` before the first lookup.
    deliveries_rows: Option<(i64, i64)>,
    /// `local_images` read from an `event_msg` `user_message` that preceded
    /// its matching `response_item` `message`.
    pending_user_images: Vec<String>,
    /// Index of the most recently emitted user text item, so a trailing
    /// `event_msg` `user_message` carrying `local_images` can attach to it.
    last_user_item: Option<usize>,
    /// The model the turn being read runs on. Codex names it once, in the
    /// `turn_context` that opens each turn, so every item below one belongs
    /// to it until the next one says otherwise — which is the only record of
    /// a silent downgrade mid-session. `None` before the first one: the
    /// rollout has not said yet, and guessing would attribute a turn to the
    /// wrong model.
    model: Option<String>,
    /// The mentioned-file chips.
    mentions: Mentions,
    /// How many items the parse made: a parse goes on from those items alone.
    made: usize,
}

impl CodexParse {
    fn new(file_path: &Path) -> Self {
        Self {
            session_id: session_id_from_path(file_path),
            ..Self::default()
        }
    }

    fn ensure_deliveries(&mut self, paths: &Paths) -> Option<&mut droppen_sessions::chat_delivery::ChatDeliveries> {
        if self.session_id.is_empty() {
            return None;
        }
        if self.deliveries.is_none() {
            let deliveries = droppen_sessions::chat_delivery::ChatDeliveries::new(paths, Source::Codex, &self.session_id);
            self.deliveries_rows = deliveries.rows();
            self.deliveries = Some(deliveries);
        }
        self.deliveries.as_mut()
    }

    fn current(&self) -> bool {
        self.deliveries
            .as_ref()
            .is_none_or(|deliveries| deliveries.rows() == self.deliveries_rows)
    }

    /// Read one line of the rollout into `items`.
    fn line(&mut self, paths: &Paths, line: &str, items: &mut ItemLog) {
        if line.trim().is_empty() {
            return;
        }
        let Some(entry) = try_parse(line) else { return };
        if entry.get("type").and_then(Value::as_str) == Some("session_meta") {
            self.cwd = entry.get("payload").and_then(|p| p.get("cwd")).and_then(Value::as_str).map(str::to_owned);
            if let Some(id) = entry.get("payload").and_then(|p| p.get("id")).and_then(Value::as_str) {
                if !id.is_empty() {
                    self.session_id = id.to_string();
                }
            }
            if let Some(cwd) = self.cwd.as_deref() {
                if Path::new(cwd) == droppen_sessions::chats_cwd(paths) {
                    self.is_chat = true;
                    let _ = self.ensure_deliveries(paths);
                }
            }
            return;
        }
        if entry.get("type").and_then(Value::as_str) == Some("turn_context") {
            self.model = entry
                .get("payload")
                .and_then(Value::as_object)
                .and_then(|payload| payload.get("model"))
                .and_then(Value::as_str)
                .filter(|model| !model.trim().is_empty())
                .map(str::to_owned);
            return;
        }
        let Some(payload) = entry.get("payload").and_then(Value::as_object) else {
            return;
        };
        let timestamp = entry.get("timestamp").and_then(Value::as_str);
        let model = self.model.as_deref();
        let context = Context {
            home: &paths.home,
            cwd: self.cwd.as_deref(),
        };

        match entry.get("type").and_then(Value::as_str) {
            Some("event_msg") => match payload.get("type").and_then(Value::as_str) {
                Some("item_completed") => {
                    self.last_user_item = None;
                    self.tools.item_completed(items, payload, timestamp, model, context);
                }
                Some("user_message") => {
                    let local_images: Vec<String> = payload
                        .get("local_images")
                        .and_then(Value::as_array)
                        .map(|list| {
                            list.iter()
                                .filter_map(Value::as_str)
                                .filter(|path| !path.trim().is_empty())
                                .map(str::to_owned)
                                .collect()
                        })
                        .unwrap_or_default();
                    if !local_images.is_empty() {
                        if let Some(idx) = self.last_user_item.take() {
                            if let Some(item) = items.get_mut(idx) {
                                merge_images(item, &local_images);
                                return;
                            }
                        }
                        self.pending_user_images.extend(local_images);
                    }
                }
                _ => {}
            },
            Some("response_item") => match payload.get("type").and_then(Value::as_str) {
                Some("message") => self.push_message(paths, items, payload, timestamp),
                Some("reasoning") => {
                    self.last_user_item = None;
                    push_reasoning(items, payload, timestamp, model);
                }
                Some("custom_tool_call") | Some("function_call") | Some("local_shell_call") => {
                    self.last_user_item = None;
                    self.tools.call(items, payload, timestamp, model);
                }
                Some("function_call_output") | Some("custom_tool_call_output") => {
                    self.last_user_item = None;
                    self.tools.output(items, payload, timestamp, context);
                }
                Some("web_search_call") => {
                    self.last_user_item = None;
                    self.tools.web_search_call(items, payload, timestamp, model);
                }
                _ => {}
            },
            _ => {}
        }
    }

    /// A user or assistant message, preserving native `local_images`,
    /// `input_image` attachment-only turns, and chat delivery metadata.
    fn push_message(&mut self, paths: &Paths, items: &mut ItemLog, payload: &serde_json::Map<String, Value>, timestamp: Option<&str>) {
        // system/developer messages carry injected instructions; skip them.
        let role = match payload.get("role").and_then(Value::as_str) {
            Some("user") => Role::User,
            Some("assistant") => Role::Assistant,
            _ => return,
        };
        let parts = payload.get("content").and_then(Value::as_array).cloned().unwrap_or_default();
        if role == Role::Assistant {
            self.last_user_item = None;
            let model = self.model.as_deref();
            for part in parts {
                let Some(text) = part.get("text").and_then(Value::as_str) else {
                    continue;
                };
                if text.trim().is_empty() || is_wrapper_text(text) {
                    continue;
                }
                items.push(by_model(make_item(role, ItemKind::Text, text, timestamp), model));
            }
            return;
        }

        let has_input_image = parts.iter().any(|part| {
            part.get("type").and_then(Value::as_str) == Some("input_image") || part.get("image_url").is_some()
        });
        let text_parts: Vec<&str> = parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .filter(|text| !text.trim().is_empty() && !is_wrapper_text(text))
            .collect();
        let joined = text_parts.join("\n");
        let delivery = if self.is_chat || has_input_image {
            self.ensure_deliveries(paths)
                .and_then(|deliveries| deliveries.lookup(&joined, timestamp))
        } else {
            None
        };
        let mut extra_images = std::mem::take(&mut self.pending_user_images);
        if let Some(delivery) = &delivery {
            for path in &delivery.images {
                if !extra_images.contains(path) {
                    extra_images.push(path.clone());
                }
            }
        }
        let delivery_files: Vec<String> = delivery.as_ref().map(|d| d.files.clone()).unwrap_or_default();

        if text_parts.is_empty() {
            if has_input_image || !extra_images.is_empty() || !delivery_files.is_empty() {
                let mut item = make_item(Role::User, ItemKind::Text, "", timestamp);
                merge_images(&mut item, &extra_images);
                merge_files(&mut item, &delivery_files);
                self.last_user_item = Some(items.len());
                items.push(item);
            }
            return;
        }

        let mut attached_once = false;
        for text in text_parts {
            let mut item = TranscriptItem::user_text(text, timestamp);
            if !attached_once {
                attached_once = true;
                if !delivery_files.is_empty() {
                    item.text = droppen_sessions::util::strip_chat_file_blocks(&item.text, &delivery_files)
                        .trim()
                        .to_string();
                    merge_files(&mut item, &delivery_files);
                }
                merge_images(&mut item, &extra_images);
                self.last_user_item = Some(items.len());
            }
            items.push(item);
        }
    }
}

/// Merge `extra` image paths onto `item.images`, preserving order and avoiding duplicates.
fn merge_images(item: &mut TranscriptItem, extra: &[String]) {
    if extra.is_empty() {
        return;
    }
    let mut merged = extra.to_vec();
    if let Some(existing) = item.images.take() {
        for path in existing {
            if !merged.contains(&path) {
                merged.push(path);
            }
        }
    }
    item.images = Some(merged);
}

/// Merge `extra` file paths onto `item.files`, preserving order and avoiding duplicates.
fn merge_files(item: &mut TranscriptItem, extra: &[String]) {
    if extra.is_empty() {
        return;
    }
    let mut merged: Vec<droppen_sessions::util::FileRef> = extra
        .iter()
        .map(|path| droppen_sessions::util::FileRef {
            name: Path::new(path)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            path: path.clone(),
        })
        .collect();
    if let Some(existing) = item.files.take() {
        for file in existing {
            if !merged.iter().any(|seen| seen.path == file.path) {
                merged.push(file);
            }
        }
    }
    item.files = Some(merged);
}

/// Codex's parse, which the loader goes on from.
impl Resumable for CodexSessions {
    fn read<'a>(&'a self, paths: &'a Paths, file_path: &'a Path, lines: ResumableLines) -> BoxFuture<'a, std::io::Result<Resumed>> {
        Box::pin(run(paths, lines, CodexParse::new(file_path), ItemLog::new()))
    }

    // Not when the items are not the ones the parse made, nor when delivery rows moved.
    fn resume<'a>(
        &'a self,
        paths: &'a Paths,
        _file_path: &'a Path,
        lines: ResumableLines,
        items: Vec<std::sync::Arc<TranscriptItem>>,
        state: Box<dyn std::any::Any + Send>,
    ) -> BoxFuture<'a, std::io::Result<Option<Resumed>>> {
        Box::pin(async move {
            let Ok(parse) = state.downcast::<CodexParse>() else {
                return Ok(None);
            };
            if items.len() != parse.made || !parse.current() {
                return Ok(None);
            }
            run(paths, lines, *parse, ItemLog::resume(items)).await.map(Some)
        })
    }

    fn inputs<'a>(&'a self, paths: &'a Paths, file_path: &'a Path) -> BoxFuture<'a, u64> {
        Box::pin(async move {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            let session = session_id_from_path(file_path);
            droppen_sessions::chat_delivery::ChatDeliveries::new(paths, Source::Codex, &session)
                .rows()
                .hash(&mut hasher);
            hasher.finish()
        })
    }
}

/// Read `lines` into `items` with `parse`, and annotate the files named.
async fn run(paths: &Paths, mut lines: ResumableLines, mut parse: CodexParse, mut items: ItemLog) -> std::io::Result<Resumed> {
    while let Some(line) = lines.next_line().await? {
        parse.line(paths, &line, &mut items);
    }
    parse.mentions.annotate(&paths.home, &mut items, parse.cwd.as_deref(), file_citations).await;
    parse.made = items.len();
    let point = lines.point();
    let (items, changed_from) = items.into_parts();
    Ok(Resumed {
        items,
        changed_from,
        point,
        state: Box::new(parse),
    })
}

/// Attribute an agent-produced item to the model of the turn it came from.
fn by_model(mut item: TranscriptItem, model: Option<&str>) -> TranscriptItem {
    item.model = model.map(str::to_owned);
    item
}

/// Extended thinking, which Codex re-emits cumulatively.
fn push_reasoning(items: &mut ItemLog, payload: &serde_json::Map<String, Value>, timestamp: Option<&str>, model: Option<&str>) {
    let summaries = payload.get("summary").and_then(Value::as_array).cloned().unwrap_or_default();
    let text = summaries
        .iter()
        .filter_map(|entry| entry.get("text").and_then(Value::as_str))
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    let text = text.trim();
    if text.is_empty() {
        return;
    }

    // Each reasoning entry extends the last, so keep only the longest variant
    // instead of stacking near-duplicates.
    if let Some(previous) = items.last() {
        if previous.kind == ItemKind::Thinking && (text.starts_with(&previous.text) || previous.text.starts_with(text)) {
            if text.len() > previous.text.len() {
                let index = items.len() - 1;
                items.replace(index, by_model(make_item(Role::Assistant, ItemKind::Thinking, text, timestamp), model));
            }
            return;
        }
    }
    items.push(by_model(make_item(Role::Assistant, ItemKind::Thinking, text, timestamp), model));
}

/// Per-file cache for [`read_codex_context`], keyed on the on-disk path, mtime
/// and size: every open session view polls it every 2 s, and a compressed
/// rollout is decoded whole to read it.
static CONTEXT_CACHE: LazyLock<FileCache<Option<ContextUsage>>> = LazyLock::new(|| FileCache::new(CACHE_MAX));

/// Codex's occupancy: the newest `token_count` event's `last_token_usage`.
///
/// Deliberately *not* `total_token_usage`, which is cumulative over the session —
/// a long thread reports tens of millions against a 258k window, which is spend,
/// not occupancy. `last_token_usage.input_tokens` is the per-turn figure and
/// already includes whatever was replayed out of the cache, matching what the
/// Claude arm sums by hand.
async fn read_codex_context(file_path: &Path) -> Option<ContextUsage> {
    let (found, metadata) = compressed::locate(file_path).await.ok()?;
    let (mtime, len) = (mtime_ms(&metadata), metadata.len());
    if let Some(cached) = CONTEXT_CACHE.get(&found, mtime, len) {
        return cached;
    }
    let usage = read_codex_context_uncached(file_path).await;
    CONTEXT_CACHE.put(&found, mtime, len, usage.clone());
    usage
}

async fn read_codex_context_uncached(file_path: &Path) -> Option<ContextUsage> {
    let lines = read_tail_lines(file_path, droppen_sessions::context::TAIL_BYTES).await.ok()?;
    for line in lines.iter().rev() {
        let Some(entry) = try_parse(line) else { continue };
        if entry.get("type").and_then(Value::as_str) != Some("event_msg") {
            continue;
        }
        let Some(payload) = entry.get("payload").and_then(Value::as_object) else {
            continue;
        };
        if payload.get("type").and_then(Value::as_str) != Some("token_count") {
            continue;
        }
        let Some(info) = payload.get("info").and_then(Value::as_object) else {
            continue;
        };
        let window = info.get("model_context_window").and_then(Value::as_u64).filter(|w| *w > 0);
        let tokens = info
            .get("last_token_usage")
            .and_then(Value::as_object)
            .and_then(|last| last.get("input_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if tokens > 0 {
            // No model is recorded here on purpose: codex states its own window
            // on the same event, so nothing downstream needs to infer one.
            return Some(ContextUsage { tokens, window, model: None });
        }
    }
    None
}

/// Codex's quoted file directive is structured data, not a prose token. In
/// particular, spaces, Unicode and parentheses are all part of the path.
pub fn file_citations(text: &str) -> Vec<FileCitation> {
    static CITATION: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r#":codex-file-citation\{((?:[^"{}]|"(?:\\.|[^"\\])*")*)\}"#).expect("valid file-citation pattern"));
    static ATTRIBUTE: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r#"^([A-Za-z][A-Za-z0-9_-]*)\s*=\s*("(?:\\.|[^"\\])*")"#).expect("valid citation-attribute pattern"));
    CITATION
        .captures_iter(text)
        .filter_map(|citation| {
            let mut attrs = citation[1].trim();
            let mut path = None;
            while !attrs.is_empty() {
                let attribute = ATTRIBUTE.captures(attrs)?;
                let value: String = serde_json::from_str(&attribute[2]).ok()?;
                if &attribute[1] == "path" && path.replace(value).is_some() {
                    return None;
                }
                attrs = &attrs[attribute[0].len()..];
                if !attrs.is_empty() && !attrs.starts_with(char::is_whitespace) {
                    return None;
                }
                attrs = attrs.trim_start();
            }
            let path = path.filter(|p| !p.is_empty() && p.len() <= 4096 && !p.chars().any(char::is_control))?;
            Some(FileCitation {
                range: citation.get(0)?.range(),
                path,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use droppen_sessions::mentions::{annotate_mentioned_files, candidate_paths, MAX_FILES_PER_ITEM};

    fn rollout(lines: &[&str]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("rollout-2026-05-09T16-39-49-11111111-2222-3333-4444-555555555555.jsonl");
        let mut file = std::fs::File::create(&path).expect("create");
        for line in lines {
            writeln!(file, "{line}").expect("write");
        }
        (dir, path)
    }

    #[test]
    fn only_a_rollout_file_name_yields_an_id() {
        assert_eq!(
            id_from_file_name("rollout-2026-05-09T16-39-49-11111111-2222-3333-4444-555555555555.jsonl").as_deref(),
            Some("11111111-2222-3333-4444-555555555555")
        );
        assert_eq!(
            id_from_file_name("rollout-2026-05-09T16-39-49-11111111-2222-3333-4444-555555555555.jsonl.zst").as_deref(),
            Some("11111111-2222-3333-4444-555555555555"),
            "and the same rollout compressed"
        );
        assert!(id_from_file_name("rollout-2026-05-09.jsonl").is_none());
        assert!(id_from_file_name("11111111-2222-3333-4444-555555555555.jsonl").is_none());
        assert!(id_from_file_name("rollout-2026-05-09T16-39-49-11111111-2222-3333-4444-555555555555.zst").is_none());
    }

    #[tokio::test]
    async fn the_head_gives_a_cwd_and_the_first_real_user_message() {
        let (_dir, path) = rollout(&[
            r#"{"type":"session_meta","payload":{"cwd":"/w","id":"x"}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context>noise</environment_context>"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"real question"}]}}"#,
        ]);
        let meta = file_meta(&path, "abc").await.expect("meta");
        assert_eq!(meta.cwd.as_deref(), Some("/w"));
        assert_eq!(
            meta.title_fallback.as_deref(),
            Some("real question"),
            "a wrapper preamble is never the title"
        );
    }

    /// The shared attachment parser must not slice at byte 2 of a user
    /// message: a leading CJK character or emoji is three or four bytes wide.
    #[tokio::test]
    async fn a_leading_multibyte_message_parses_without_panicking() {
        for text in [
            "所以结论呢我们应该怎么办",
            "😀 emoji first",
            "a你好世界 mixed",
            "日本語のメッセージです、これはテストです",
        ] {
            let line = serde_json::json!({
                "type": "response_item",
                "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": text}]},
            })
            .to_string();
            let (dir, path) = rollout(&[r#"{"type":"session_meta","payload":{"cwd":"/w","id":"x"}}"#, &line]);
            let paths = Paths::new(dir.path().to_path_buf());
            let items = parse_codex_transcript(&paths, &path).await.expect("parse");
            assert!(items.iter().any(|item| item.text == text), "the message survives: {items:?}");
            assert!(items.iter().all(|item| item.files.is_none()));
        }
    }

    /// Opener-heavy text is scanned once, not from every opener.
    #[tokio::test]
    async fn opener_heavy_text_parses_within_a_time_bound() {
        let text = vec!["----- BEGIN ATTACHED FILE: /u/a.txt -----"; 8_000].join("\n");
        assert!(text.len() > 300_000);
        let line = serde_json::json!({
            "type": "response_item",
            "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": text}]},
        })
        .to_string();
        let (dir, path) = rollout(&[r#"{"type":"session_meta","payload":{"cwd":"/w","id":"x"}}"#, &line]);
        let paths = Paths::new(dir.path().to_path_buf());
        let started = std::time::Instant::now();
        let items = parse_codex_transcript(&paths, &path).await.expect("parse");
        assert!(items.iter().any(|item| item.text.starts_with("----- BEGIN ATTACHED FILE:")));
        assert!(items.iter().all(|item| item.files.is_none()));
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "300 KB took {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn status_comes_from_the_last_meaningful_tail_entry() {
        let (_dir, waiting) = rollout(&[r#"{"type":"event_msg","payload":{"type":"agent_message"}}"#]);
        assert_eq!(codex_status(&waiting, now_ms()).await, SessionStatus::Waiting);

        let (_dir2, running) = rollout(&[
            r#"{"type":"event_msg","payload":{"type":"agent_message"}}"#,
            r#"{"type":"event_msg","payload":{"type":"user_message"}}"#,
            r#"{"type":"event_msg","payload":{"type":"token_count"}}"#,
        ]);
        assert_eq!(
            codex_status(&running, now_ms()).await,
            SessionStatus::Running,
            "token_count carries no signal, so the user message decides"
        );

        let (_dir3, tool) = rollout(&[r#"{"type":"response_item","payload":{"type":"function_call","name":"exec_command"}}"#]);
        assert_eq!(codex_status(&tool, now_ms()).await, SessionStatus::Running);

        let (_dir4, old) = rollout(&[r#"{"type":"event_msg","payload":{"type":"user_message"}}"#]);
        assert_eq!(
            codex_status(&old, now_ms() - ACTIVE_WINDOW_MS - 1).await,
            SessionStatus::Idle,
            "an untouched session is idle whatever its tail says"
        );
    }

    /// Codex has nothing to ask with — approvals are off and every interactive
    /// request its app server makes is refused — so a finished turn is a wait
    /// and never a question.
    #[tokio::test]
    async fn a_finished_codex_turn_waits_but_never_asks() {
        let (_dir, path) = rollout(&[r#"{"type":"event_msg","payload":{"type":"agent_message"}}"#]);
        let meta = FileMeta {
            id: "t".into(),
            file_path: path,
            cwd: None,
            title_fallback: None,
            updated_ms: now_ms(),
            updated_at: String::new(),
            created_at: String::new(),
            size_bytes: 0,
        };
        let summary = with_codex_status(meta_to_summary(&meta, &HashMap::new()), meta.updated_ms).await;
        assert_eq!((summary.status, summary.asking), (SessionStatus::Waiting, false));
    }

    #[tokio::test]
    async fn a_transcript_normalises_messages_reasoning_and_tools() {
        let (dir, path) = rollout(&[
            r#"{"type":"response_item","timestamp":"2026-05-09T16:39:50.000Z","payload":{"type":"message","role":"system","content":[{"text":"instructions"}]}}"#,
            r#"{"type":"response_item","timestamp":"2026-05-09T16:39:51.000Z","payload":{"type":"message","role":"user","content":[{"text":"do it"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"reasoning","summary":[{"text":"think"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"reasoning","summary":[{"text":"think harder"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"ls\"}"}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call_output","output":"a.txt\nb.txt"}}"#,
            r#"{"type":"event_msg","payload":{"type":"token_count"}}"#,
        ]);
        let items = parse_codex_transcript(&Paths::new(dir.path().to_path_buf()), &path).await.expect("parse");

        assert_eq!(items.len(), 4, "the system message and the event_msg are not transcript items");
        assert_eq!(items[0].role, Role::User);
        assert_eq!(items[0].text, "do it");
        assert_eq!(items[0].timestamp.as_ref().map(String::as_str), Some("2026-05-09T16:39:51.000Z"));
        assert_eq!(items[1].kind, ItemKind::Thinking);
        assert_eq!(items[1].text, "think harder", "cumulative reasoning replaces its own prefix");
        assert_eq!(items[2].kind, ItemKind::ToolUse);
        assert_eq!(items[2].text, "ls", "a codex command has no description, so the row is the command");
        assert_eq!(items[3].kind, ItemKind::ToolResult);
        assert_eq!(items[3].role, Role::User);
        assert_eq!(items[3].text, "a.txt");
    }

    #[tokio::test]
    async fn an_attachment_suffix_becomes_files_on_the_item() {
        let (dir, path) = rollout(&[
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"text":"look at this\n\n[1 attached file(s) — view with the Read tool:]\n- /tmp/a.png\n"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"text":"new wording\n\n[1 attached file(s):]\n- /tmp/b.txt\n"}]}}"#,
        ]);
        let items = parse_codex_transcript(&Paths::new(dir.path().to_path_buf()), &path).await.expect("parse");
        assert_eq!(items[0].text, "look at this");
        assert_eq!(items[0].images.as_deref(), Some(["/tmp/a.png".to_string()].as_slice()));
        assert_eq!(items[1].text, "new wording");
        assert_eq!(items[1].files.as_deref().unwrap()[0].path, "/tmp/b.txt");
    }

    /// Codex records native image attachments via `event_msg` `user_message`
    /// (`local_images`) alongside `response_item` `input_image` parts, in
    /// either order, and instant chats inline text files via `chat_file_block`.
    #[tokio::test]
    async fn codex_local_images_and_chat_inlines_render_in_transcript() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(dir.path().to_path_buf());
        let chats = droppen_sessions::chats_cwd(&paths);
        let note = paths.uploads_dir().join("u/note.txt").to_string_lossy().into_owned();
        let img1 = paths.uploads_dir().join("u/one.png").to_string_lossy().into_owned();
        let img2 = paths.uploads_dir().join("u/two.png").to_string_lossy().into_owned();
        let img3 = paths.uploads_dir().join("u/three.png").to_string_lossy().into_owned();
        let chat_text = format!("review{}", droppen_sessions::util::chat_file_block(&note, "hello"));
        droppen_sessions::chat_delivery::record(
            &paths,
            Source::Codex,
            "11111111-1111-1111-1111-111111111111",
            "m-1",
            &chat_text,
            &[img3.clone()],
            &[note.clone()],
        );

        let lines = [
            serde_json::json!({
                "type": "session_meta",
                "payload": { "id": "11111111-1111-1111-1111-111111111111", "cwd": chats.to_string_lossy() }
            }),
            // Case 1: event_msg before response_item
            serde_json::json!({
                "type": "event_msg",
                "timestamp": "2099-01-01T00:00:01.000Z",
                "payload": { "type": "user_message", "message": "first", "local_images": [img1] }
            }),
            serde_json::json!({
                "type": "response_item",
                "timestamp": "2099-01-01T00:00:01.000Z",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [
                        { "type": "input_text", "text": "first" },
                        { "type": "input_image", "image_url": "data:image/png;base64,AAAA" }
                    ]
                }
            }),
            // Case 2: image-only response_item followed by trailing event_msg
            serde_json::json!({
                "type": "response_item",
                "timestamp": "2099-01-01T00:00:02.000Z",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [
                        { "type": "input_image", "image_url": "data:image/png;base64,BBBB" }
                    ]
                }
            }),
            serde_json::json!({
                "type": "event_msg",
                "timestamp": "2099-01-01T00:00:02.000Z",
                "payload": { "type": "user_message", "message": "", "local_images": [img2] }
            }),
            // Case 3: chat turn with inlined file block stripped via chat_deliveries
            serde_json::json!({
                "type": "response_item",
                "timestamp": "2099-01-01T00:00:03.000Z",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [
                        { "type": "input_text", "text": chat_text },
                        { "type": "input_image", "image_url": "data:image/png;base64,CCCC" }
                    ]
                }
            }),
        ];
        let path = dir.path().join("rollout-2099-01-01T00-00-00-11111111-1111-1111-1111-111111111111.jsonl");
        let body: String = lines.iter().map(|line| format!("{line}\n")).collect();
        std::fs::write(&path, body).expect("write");

        let items = parse_codex_transcript(&paths, &path).await.expect("parse");
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].text, "first");
        assert_eq!(items[0].images.as_deref(), Some([img1].as_slice()));
        assert_eq!(items[1].text, "");
        assert_eq!(items[1].images.as_deref(), Some([img2].as_slice()));
        assert_eq!(items[2].text, "review");
        assert_eq!(items[2].images.as_deref(), Some([img3].as_slice()));
        assert_eq!(items[2].files.as_deref().unwrap()[0].path, note);
    }

    #[tokio::test]
    async fn the_cli_choice_comes_from_the_newest_turn_context() {
        let (_dir, path) = rollout(&[
            r#"{"type":"turn_context","timestamp":"2026-05-09T16:00:00.000Z","payload":{"model":"gpt-5.4","effort":"low","approval_policy":"never","sandbox_policy":{"type":"read-only"}}}"#,
            r#"{"type":"turn_context","timestamp":"2026-05-09T17:00:00.000Z","payload":{"model":"gpt-5.5","effort":"high","approval_policy":"never","sandbox_policy":{"type":"danger-full-access"}}}"#,
        ]);
        let choice = read_codex_cli_choice(&path).await.expect("choice");
        assert_eq!(choice.model.as_ref().map(String::as_str), Some("gpt-5.5"));
        assert_eq!(choice.effort.as_ref().map(String::as_str), Some("high"));
        assert_eq!(
            choice.permission.as_ref().map(String::as_str),
            Some("full-access"),
            "the sandbox the newest turn ran in"
        );
        assert_eq!(choice.at.as_ref().map(String::as_str), Some("2026-05-09T17:00:00.000Z"));
    }

    /// Codex writes a `turn_context` only as a turn starts, and one turn's
    /// output can run to many MB: the reading goes back as far as it takes.
    #[tokio::test]
    async fn the_cli_choice_is_read_past_a_long_turn() {
        let output = format!(
            r#"{{"type":"response_item","timestamp":"2026-05-09T17:00:01.000Z","payload":{{"type":"function_call_output","output":"{}"}}}}"#,
            "x".repeat(3 * 1024 * 1024)
        );
        let (_dir, path) = rollout(&[
            r#"{"type":"turn_context","timestamp":"2026-05-09T17:00:00.000Z","payload":{"model":"gpt-5.5","effort":"high","approval_policy":"never","sandbox_policy":{"type":"workspace-write"}}}"#,
            &output,
        ]);
        let choice = read_codex_cli_choice(&path).await.expect("choice");
        assert_eq!((choice.model.as_ref().map(String::as_str), choice.effort.as_ref().map(String::as_str)), (Some("gpt-5.5"), Some("high")));
        assert_eq!(choice.permission.as_ref().map(String::as_str), Some("auto"));
    }

    /// Each droppen mode round-trips to the policy codex records for it, and a
    /// turn that would ask for approvals (or ran an envelope droppen does not
    /// map) settles as "no reading" rather than as an older turn's mode.
    #[tokio::test]
    async fn a_turn_that_asked_for_approvals_records_no_permission_reading() {
        for (policy, expected) in [
            (r#"{"type":"workspace-write"}"#, Some("auto")),
            (r#"{"type":"read-only"}"#, Some("read-only")),
            (r#"{"type":"danger-full-access"}"#, Some("full-access")),
            (r#""workspace-write""#, Some("auto")),
            (r#"{"type":"custom"}"#, None),
        ] {
            let payload = format!(r#"{{"model":"gpt-5.5","approval_policy":"never","sandbox_policy":{policy}}}"#);
            let line = format!(r#"{{"type":"turn_context","timestamp":"2026-05-09T17:00:00.000Z","payload":{payload}}}"#);
            let (_dir, path) = rollout(&[&line]);
            let choice = read_codex_cli_choice(&path).await.expect("choice");
            assert_eq!(choice.permission.as_ref().map(String::as_str), expected, "{policy}");
        }

        let (_dir, path) = rollout(&[
            r#"{"type":"turn_context","timestamp":"2026-05-09T16:00:00.000Z","payload":{"model":"gpt-5.4","approval_policy":"never","sandbox_policy":{"type":"read-only"}}}"#,
            r#"{"type":"turn_context","timestamp":"2026-05-09T17:00:00.000Z","payload":{"model":"gpt-5.5","approval_policy":"on-request","sandbox_policy":{"type":"workspace-write"}}}"#,
        ]);
        let choice = read_codex_cli_choice(&path).await.expect("choice");
        assert_eq!(
            choice.permission.as_ref().map(String::as_str),
            None,
            "an interactive session's mode is not proof of what a headless droppen run would do"
        );
    }

    /// Codex names the model once per turn, in the `turn_context` that opens it,
    /// so an item takes the newest one above it — and a downgrade is visible only
    /// as the next `turn_context` saying something else.
    #[tokio::test]
    async fn items_take_the_model_of_the_newest_turn_context_above_them() {
        let (dir, path) = rollout(&[
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"text":"before any turn"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"text":"unattributed"}]}}"#,
            r#"{"type":"turn_context","payload":{"model":"gpt-5.5","effort":"high"}}"#,
            r#"{"type":"response_item","payload":{"type":"reasoning","summary":[{"text":"think"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"text":"from the big one"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"ls\"}"}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call_output","output":"a.txt"}}"#,
            r#"{"type":"turn_context","payload":{"model":"gpt-5.5-codex-mini","effort":"low"}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"text":"again"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"text":"from the small one"}]}}"#,
        ]);
        let items = parse_codex_transcript(&Paths::new(dir.path().to_path_buf()), &path).await.expect("parse");

        assert_eq!(items.len(), 8, "a turn_context is context, not an item");
        assert_eq!(items[0].model, None, "nothing the user typed is attributed to a model");
        assert_eq!(items[1].model, None, "before the first turn_context the rollout has not said");
        assert_eq!(items[2].kind, ItemKind::Thinking);
        for item in &items[2..5] {
            assert_eq!(item.model.as_deref(), Some("gpt-5.5"), "thinking, text and tool calls alike");
        }
        assert_eq!(items[4].kind, ItemKind::ToolUse);
        assert_eq!(items[5].model, None, "a tool result is not the agent's own item");
        assert_eq!(items[6].model, None);
        assert_eq!(
            items[7].model.as_deref(),
            Some("gpt-5.5-codex-mini"),
            "the later turn_context relabels everything after it"
        );
    }

    #[tokio::test]
    async fn a_traversing_id_never_resolves() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(dir.path().to_path_buf());
        assert!(find_codex_session(&paths, "../../etc/passwd").await.is_none());
        assert!(find_codex_session(&paths, "").await.is_none());
    }

    /// A thread the user started in their own terminal is nobody's here — and
    /// it is still reached through this server, which is what the row says.
    ///
    /// The other half of `claude::tests::a_discovered_session_is_reachable_...`,
    /// on the CLI where discovery has no root to distinguish "mine" by.
    #[tokio::test]
    async fn a_discovered_thread_names_the_server_it_is_reachable_through() {
        let _guard = droppen_sessions::index::exclusive().await;
        let home = tempfile::tempdir().expect("tempdir");
        let paths = Paths::for_instance(home.path().to_path_buf(), "alice");

        // No `state_5.sqlite`, so discovery falls back to scanning rollouts —
        // which is the path a fresh machine takes anyway.
        let id = "aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa";
        let day = paths.codex_sessions().join("2026").join("09").join("21");
        std::fs::create_dir_all(&day).expect("rollout dir");
        std::fs::write(
            day.join(format!("rollout-2026-09-21T10-00-00-{id}.jsonl")),
            "{\"type\":\"session_meta\",\"payload\":{\"cwd\":\"/w\",\"id\":\"x\"}}\n",
        )
        .expect("rollout");

        let listed = list_codex_sessions(&paths).await;
        let row = listed.iter().find(|row| row.id == id).expect("the thread is listed");
        assert_eq!(row.scope, SessionScope::External, "the user's own thread is not this server's to drive");
        assert_eq!(row.server, "alice", "but this server is where it can be reached");
        let found = find_codex_session(&paths, id).await.expect("the same row, one at a time");
        assert_eq!((found.scope, found.server.as_str()), (SessionScope::External, "alice"));

        // Recorded as this instance's own: the value now comes off the row.
        CodexSessions.record_owned(&paths, id).await.expect("record");
        let mine = find_codex_session(&paths, id).await.expect("the row");
        assert_eq!(mine.scope, SessionScope::Owned);
        assert_eq!(mine.server, "alice");
    }

    /// A rollout head is up to 512 KiB, so this is the read most worth not
    /// repeating after a restart — and the one whose payload has to survive a
    /// serialise/deserialise round trip that nothing else in this file does.
    #[tokio::test]
    async fn a_rollout_read_once_is_not_read_again_after_a_restart() {
        let _guard = droppen_sessions::index::exclusive().await;
        let home = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(home.path().to_path_buf());
        droppen_sessions::index::install(&paths);

        let id = "durable-index-fixture";
        let (_dir, path) = rollout(&[
            r#"{"type":"session_meta","payload":{"cwd":"/w","id":"x"}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"from the rollout"}]}}"#,
        ]);
        let first = file_meta(&path, id).await.expect("meta");
        assert_eq!(first.title_fallback.as_deref(), Some("from the rollout"));

        META_CACHE.clear();
        let index = droppen_sessions::index::open(&paths);
        let metadata = std::fs::metadata(&path).expect("stat");
        let planted = FileMeta {
            title_fallback: Some("read out of the index".to_string()),
            ..first.clone()
        };
        index.remember_summary(Source::Codex, id, droppen_sessions::index::Watermark::of(&path, &metadata), &planted);

        let after = file_meta(&path, id).await.expect("meta");
        assert_eq!(
            after.title_fallback.as_deref(),
            Some("read out of the index"),
            "the head is not parsed again for a rollout that has not moved"
        );
        assert_eq!(after.cwd.as_deref(), Some("/w"), "and the rest of the row round-trips intact");
    }

    /// Codex's own compression, for the tests of what it leaves behind.
    mod compressed_rollouts {
        use super::*;

        const ID: &str = "aaaaaaaa-1111-4111-8111-aaaaaaaaaaab";

        fn text() -> String {
            [
                r#"{"type":"session_meta","timestamp":"2026-05-09T16:39:49.000Z","payload":{"id":"x","cwd":"/w"}}"#,
                r#"{"type":"turn_context","timestamp":"2026-05-09T16:39:50.000Z","payload":{"model":"gpt-5.5","effort":"high"}}"#,
                r#"{"type":"response_item","timestamp":"2026-05-09T16:39:51.000Z","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"a week ago"}]}}"#,
                r#"{"type":"response_item","timestamp":"2026-05-09T16:39:52.000Z","payload":{"type":"reasoning","summary":[{"text":"think"}]}}"#,
                r#"{"type":"response_item","timestamp":"2026-05-09T16:39:53.000Z","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"still here"}]}}"#,
            ]
            .join("\n")
                + "\n"
        }

        fn rollout_in(paths: &Paths, id: &str) -> PathBuf {
            let day = paths.codex_sessions().join("2026").join("05").join("09");
            std::fs::create_dir_all(&day).expect("rollout dir");
            day.join(format!("rollout-2026-05-09T16-39-49-{id}.jsonl"))
        }

        /// Compress `plain` as Codex does: `<name>.zst` beside it, with its
        /// mtime, and the plain file deleted.
        fn compress_as_codex(plain: &Path) -> PathBuf {
            let text = std::fs::read(plain).expect("read");
            let mtime = std::fs::metadata(plain).and_then(|metadata| metadata.modified()).expect("mtime");
            let zst = compressed::compressed_path(plain);
            std::fs::write(&zst, compressed::compress(&text)).expect("zst");
            set_mtime(&zst, mtime);
            std::fs::remove_file(plain).expect("rm");
            zst
        }

        /// And back, as Codex does before it appends: the plain file, with the
        /// compressed one's mtime, and the compressed one deleted.
        fn decompress_as_codex(plain: &Path, text: &str) {
            let zst = compressed::compressed_path(plain);
            let mtime = std::fs::metadata(&zst).and_then(|metadata| metadata.modified()).expect("mtime");
            std::fs::write(plain, text).expect("plain");
            set_mtime(plain, mtime);
            std::fs::remove_file(zst).expect("rm");
        }

        fn set_mtime(path: &Path, mtime: std::time::SystemTime) {
            std::fs::File::options()
                .write(true)
                .open(path)
                .and_then(|file| file.set_modified(mtime))
                .expect("mtime");
        }

        /// Codex's thread index, with its spawn edges, and the threads `rows`
        /// (`id`, `source`, nickname, parent): each row names the plain
        /// rollout and goes on naming it.
        fn state_db(paths: &Paths, rows: &[(&str, &str, Option<&str>, Option<&str>)]) {
            let connection = rusqlite::Connection::open(CodexHome::of(paths).state_db()).expect("state db");
            connection
                .execute_batch(
                    "CREATE TABLE threads (
                        id TEXT PRIMARY KEY, title TEXT, first_user_message TEXT, cwd TEXT,
                        git_branch TEXT, updated_at INTEGER, updated_at_ms INTEGER,
                        rollout_path TEXT, archived INTEGER, source TEXT, created_at INTEGER,
                        agent_nickname TEXT, agent_role TEXT
                     );
                     CREATE TABLE thread_spawn_edges (parent_thread_id TEXT NOT NULL, child_thread_id TEXT NOT NULL PRIMARY KEY, status TEXT NOT NULL);",
                )
                .expect("schema");
            for (id, source, nickname, parent) in rows {
                connection
                    .execute(
                        "INSERT INTO threads VALUES (?1, 'a quiet week', 'a week ago', '/w', 'main', 1778344793, 1778344793000, ?2, 0, ?3, 1778344789, ?4, NULL)",
                        rusqlite::params![id, rollout_in(paths, id).to_string_lossy(), source, nickname],
                    )
                    .expect("thread");
                if let Some(parent) = parent {
                    connection
                        .execute("INSERT INTO thread_spawn_edges VALUES (?1, ?2, 'open')", [parent, id])
                        .expect("edge");
                }
            }
        }

        async fn listed(paths: &Paths, id: &str) -> Option<SessionSummary> {
            list_codex_sessions(paths).await.into_iter().find(|row| row.id == id)
        }

        fn sources() -> droppen_sessions::TranscriptSources {
            let mut sources = droppen_sessions::TranscriptSources::default();
            sources.register(std::sync::Arc::new(CodexSessions));
            sources
        }

        /// The row's transcript as the feed, the history and the cloud copy
        /// read it: its signature, its items and its fingerprint chain, read
        /// anew rather than out of the parse cache.
        async fn read(paths: &Paths, row: &SessionSummary) -> (String, Value, Vec<droppen_sessions::loader::Fp>) {
            let path = Path::new(&row.file_path);
            let sig = droppen_sessions::file_signature(path).await.expect("a signature");
            droppen_sessions::loader::forget_transcript(path);
            let transcript = sources().load(paths, Source::Codex, path, &sig).await;
            let items = serde_json::to_value(transcript.items.as_ref()).expect("json");
            (sig, items, transcript.chain().to_vec())
        }

        /// What the Codex desktop app does to a thread idle for a week: the
        /// rollout becomes `.jsonl.zst`, the plain file is deleted, and the
        /// state database goes on naming the plain one. The thread is still
        /// the same session: the same row (its plain path, the size of its
        /// text), the same signature, the same items and the same fingerprint
        /// chain, so nothing above the readers sees a change, the cloud copy
        /// included. Decompressed and appended to, it reads on; while both
        /// forms are on disk the plain one is read, as Codex reads it.
        #[tokio::test]
        async fn a_rollout_codex_compressed_is_the_same_session() {
            let _guard = droppen_sessions::index::exclusive().await;
            let home = tempfile::tempdir().expect("tempdir");
            let paths = Paths::new(home.path().to_path_buf());
            let plain = rollout_in(&paths, ID);
            std::fs::write(&plain, text()).expect("rollout");
            state_db(&paths, &[(ID, "cli", None, None)]);

            let before = listed(&paths, ID).await.expect("listed");
            let read_before = read(&paths, &before).await;
            assert_eq!(read_before.1.as_array().map(Vec::len), Some(3), "{}", read_before.1);

            compress_as_codex(&plain);
            let row = listed(&paths, ID).await.expect("a compressed thread is still listed");
            assert_eq!(
                row.file_path,
                plain.to_string_lossy(),
                "the row names the plain file, as the database does"
            );
            assert_eq!(row.size_bytes, text().len() as u64, "the size of the text, not of its compressed form");
            assert_eq!(
                serde_json::to_value(&row).expect("json"),
                serde_json::to_value(&before).expect("json"),
                "the same row"
            );
            assert_eq!(read(&paths, &row).await, read_before, "the same signature, items and chain");
            let found = find_codex_session(&paths, ID).await.expect("and it opens by its id");
            assert_eq!(found.file_path, row.file_path);
            let choice = read_codex_cli_choice(&plain).await.expect("a choice");
            assert_eq!(choice.model.0.as_deref(), Some("gpt-5.5"), "the tail is decoded too");

            // Codex decompresses before it appends: still the same session.
            decompress_as_codex(&plain, &text());
            assert_eq!(read(&paths, &listed(&paths, ID).await.expect("listed")).await, read_before);
            let appended = r#"{"type":"response_item","timestamp":"2026-05-17T09:00:00.000Z","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"back again"}]}}"#;
            std::fs::write(&plain, format!("{}{appended}\n", text())).expect("appended");
            let (_, items, chain) = read(&paths, &listed(&paths, ID).await.expect("listed")).await;
            assert_eq!(
                items.as_array().and_then(|items| items.last()).map(|item| &item["text"]),
                Some(&Value::from("back again"))
            );
            assert_eq!(chain[..read_before.2.len()], read_before.2[..], "the chain grows from where it was");

            // Mid-way through either, both forms are on disk: the plain one is read.
            std::fs::write(compressed::compressed_path(&plain), compressed::compress(text().as_bytes())).expect("zst");
            let (_, items, _) = read(&paths, &listed(&paths, ID).await.expect("listed")).await;
            assert_eq!(items.as_array().map(Vec::len), Some(4));
            std::fs::remove_file(&plain).expect("rm");
            std::fs::remove_file(compressed::compressed_path(&plain)).expect("rm");
            assert!(listed(&paths, ID).await.is_none(), "with neither, the thread is not offered");
            assert!(find_codex_session(&paths, ID).await.is_none());
        }

        /// Subagent threads Codex compressed are still in their parent's tree,
        /// still say how their last turn ended, and still open by their id.
        /// How it ended is read once per file: more of them than the decoded
        /// tails kept, made unreadable at the same length and mtime between
        /// two passes, still answer from what the first pass read.
        #[tokio::test]
        async fn compressed_subagents_stay_in_the_tree_and_open() {
            let _guard = droppen_sessions::index::exclusive().await;
            let home = tempfile::tempdir().expect("tempdir");
            let paths = Paths::new(home.path().to_path_buf());
            let failed = r#"{"type":"event_msg","timestamp":"2026-05-09T16:40:00.000Z","payload":{"type":"error","message":"boom"}}"#;
            let children: Vec<String> = (0..6).map(|n| format!("cccccccc-1111-4111-8111-cccccccccc{n:02}")).collect();
            std::fs::write(rollout_in(&paths, ID), text()).expect("parent");
            let spawned = format!(r#"{{"subagent":{{"thread_spawn":{{"parent_thread_id":"{ID}","depth":1}}}}}}"#);
            let mut rows = vec![(ID, "cli", None, None)];
            for child in &children {
                std::fs::write(rollout_in(&paths, child), format!("{}{failed}\n", text())).expect("child");
                compress_as_codex(&rollout_in(&paths, child));
                rows.push((child.as_str(), spawned.as_str(), Some("Turing"), Some(ID)));
            }
            state_db(&paths, &rows);

            async fn tree(paths: &Paths) -> Vec<(String, SessionChildStatus)> {
                let mut parent = listed(paths, ID).await.expect("the parent");
                droppen_sessions::Transcripts::children(&CodexSessions, paths, vec![&mut parent], &BTreeMap::new()).await;
                let mut tree: Vec<_> = parent.children.into_iter().map(|child| (child.id, child.status)).collect();
                tree.sort_by(|a, b| a.0.cmp(&b.0));
                tree
            }
            let expected: Vec<_> = children.iter().map(|child| (child.clone(), SessionChildStatus::Failed)).collect();
            assert_eq!(tree(&paths).await, expected, "each compressed subagent, and how it ended");

            let child = find_codex_session(&paths, &children[0])
                .await
                .expect("a compressed subagent opens by its id");
            assert_eq!(child.parent_id.0.as_deref(), Some(ID));
            assert_eq!(child.file_path, rollout_in(&paths, &children[0]).to_string_lossy());

            for child in &children {
                let zst = compressed::compressed_path(&rollout_in(&paths, child));
                let metadata = std::fs::metadata(&zst).expect("stat");
                std::fs::write(&zst, vec![0u8; metadata.len() as usize]).expect("unreadable");
                set_mtime(&zst, metadata.modified().expect("mtime"));
            }
            assert_eq!(tree(&paths).await, expected, "not read again");
        }

        /// Five or more open views on different compressed rollouts exceed the
        /// 4-entry decoded-tail LRU in `compressed.rs`; caching the derived
        /// model choice and context usage per `(path, mtime, len)` keeps every
        /// subsequent 2 s poll from re-decoding any of them.
        #[tokio::test]
        async fn five_or_more_compressed_threads_do_not_redecode_on_poll() {
            let home = tempfile::tempdir().expect("tempdir");
            let paths = Paths::new(home.path().to_path_buf());
            let files: Vec<(String, PathBuf)> = (1..=6)
                .map(|n| {
                    let id = format!("cccccccc-000{n}-4000-8000-00000000000{n}");
                    let plain = rollout_in(&paths, &id);
                    let body = format!(
                        concat!(
                            r#"{{"type":"session_meta","payload":{{"id":"{id}","cwd":"/tmp"}}}}"#, "\n",
                            r#"{{"type":"turn_context","payload":{{"model":"gpt-5.{n}","effort":"high","approval_policy":"never","sandbox_policy":{{"type":"workspace-write"}}}}}}"#, "\n",
                            r#"{{"type":"event_msg","payload":{{"type":"token_count","info":{{"model_context_window":200000,"last_token_usage":{{"input_tokens":{tokens}}}}}}}}}"#, "\n",
                        ),
                        id = id,
                        n = n,
                        tokens = n * 1000,
                    );
                    std::fs::write(&plain, body).expect("rollout");
                    compress_as_codex(&plain);
                    (format!("gpt-5.{n}"), plain)
                })
                .collect();

            for (idx, (model, plain)) in files.iter().enumerate() {
                let choice = read_codex_cli_choice(plain).await.expect("choice");
                assert_eq!(choice.model.0.as_deref(), Some(model.as_str()));
                let usage = read_codex_context(plain).await.expect("context");
                assert_eq!(usage.tokens, (idx as u64 + 1) * 1000);
            }

            // Overwrite every `.jsonl.zst` with unreadable bytes of the exact
            // same length and mtime: any cache miss would fail to decode.
            for (_, plain) in &files {
                let zst = compressed::compressed_path(plain);
                let metadata = std::fs::metadata(&zst).expect("stat");
                std::fs::write(&zst, vec![0u8; metadata.len() as usize]).expect("corrupt");
                set_mtime(&zst, metadata.modified().expect("mtime"));
            }

            for _ in 0..2 {
                for (idx, (model, plain)) in files.iter().enumerate() {
                    let choice = read_codex_cli_choice(plain).await.expect("cached choice");
                    assert_eq!(choice.model.0.as_deref(), Some(model.as_str()));
                    let usage = read_codex_context(plain).await.expect("cached context");
                    assert_eq!(usage.tokens, (idx as u64 + 1) * 1000);
                }
            }

            // Restoring a plain rollout invalidates the cache immediately.
            let (_, first) = &files[0];
            std::fs::write(
                first,
                concat!(
                    r#"{"type":"turn_context","payload":{"model":"gpt-5.9","effort":"medium","approval_policy":"never","sandbox_policy":{"type":"read-only"}}}"#,
                    "\n",
                    r#"{"type":"event_msg","payload":{"type":"token_count","info":{"model_context_window":200000,"last_token_usage":{"input_tokens":9999}}}}"#,
                    "\n",
                ),
            )
            .expect("restored plain");
            assert_eq!(read_codex_cli_choice(first).await.and_then(|c| c.model.0).as_deref(), Some("gpt-5.9"));
            assert_eq!(read_codex_context(first).await.map(|u| u.tokens), Some(9999));
        }

        /// After a restart (empty in-memory `FAILED` cache), the first relist
        /// reads each compressed subagent's `failed` flag from `index.db`
        /// instead of decoding every compressed subagent rollout again, and
        /// invalidates the durable entry once the rollout changes on disk.
        #[tokio::test]
        async fn compressed_subagent_failed_flag_survives_restart_via_index() {
            let _guard = droppen_sessions::index::exclusive().await;
            let home = tempfile::tempdir().expect("tempdir");
            let paths = Paths::new(home.path().to_path_buf());
            std::fs::write(rollout_in(&paths, ID), text()).expect("parent");
            compress_as_codex(&rollout_in(&paths, ID));

            let failed_id = "dddddddd-0001-4000-8000-000000000001";
            let ok_id = "dddddddd-0002-4000-8000-000000000002";
            let failed_line = r#"{"type":"event_msg","payload":{"type":"turn_aborted"}}"#;
            let ok_line = r#"{"type":"event_msg","payload":{"type":"task_complete"}}"#;
            let spawned = format!(r#"{{"subagent":{{"thread_spawn":{{"parent_thread_id":"{ID}","depth":1}}}}}}"#);

            std::fs::write(rollout_in(&paths, failed_id), format!("{}{failed_line}\n", text())).expect("failed child");
            compress_as_codex(&rollout_in(&paths, failed_id));
            std::fs::write(rollout_in(&paths, ok_id), format!("{}{ok_line}\n", text())).expect("ok child");
            compress_as_codex(&rollout_in(&paths, ok_id));
            state_db(
                &paths,
                &[
                    (ID, "cli", None, None),
                    (failed_id, spawned.as_str(), Some("Ada"), Some(ID)),
                    (ok_id, spawned.as_str(), Some("Grace"), Some(ID)),
                ],
            );

            async fn tree(paths: &Paths) -> Vec<(String, SessionChildStatus)> {
                let mut parent = listed(paths, ID).await.expect("the parent");
                droppen_sessions::Transcripts::children(&CodexSessions, paths, vec![&mut parent], &BTreeMap::new()).await;
                let mut tree: Vec<_> = parent.children.into_iter().map(|child| (child.id, child.status)).collect();
                tree.sort_by(|a, b| a.0.cmp(&b.0));
                tree
            }

            let expected = vec![
                (failed_id.to_string(), SessionChildStatus::Failed),
                (ok_id.to_string(), SessionChildStatus::Done),
            ];
            assert_eq!(tree(&paths).await, expected, "initial list records durable flags");

            // Simulate a process restart: wipe the in-memory near tier and make
            // both compressed files unreadable at the same length & mtime.
            FAILED.clear();
            for child in [failed_id, ok_id] {
                let zst = compressed::compressed_path(&rollout_in(&paths, child));
                let metadata = std::fs::metadata(&zst).expect("stat");
                std::fs::write(&zst, vec![0u8; metadata.len() as usize]).expect("unreadable");
                set_mtime(&zst, metadata.modified().expect("mtime"));
            }

            assert_eq!(tree(&paths).await, expected, "first relist after restart hits index.db without decoding");

            // Restoring a plain rollout with a completed turn invalidates the
            // cached failure immediately.
            std::fs::write(rollout_in(&paths, failed_id), format!("{}{ok_line}\n", text())).expect("recovered");
            assert_eq!(
                tree(&paths).await,
                vec![
                    (failed_id.to_string(), SessionChildStatus::Done),
                    (ok_id.to_string(), SessionChildStatus::Done),
                ]
            );
        }

        /// Without the database the rollouts are walked: a compressed one is a
        /// thread like any other, named by its plain path; one whose plain file
        /// is there too is one thread; and each counts once in the usage.
        #[tokio::test]
        async fn the_scan_finds_a_compressed_rollout_once() {
            let _guard = droppen_sessions::index::exclusive().await;
            let home = tempfile::tempdir().expect("tempdir");
            let paths = Paths::new(home.path().to_path_buf());
            let only_compressed = rollout_in(&paths, ID);
            std::fs::write(&only_compressed, text()).expect("rollout");
            compress_as_codex(&only_compressed);
            let both = "bbbbbbbb-1111-4111-8111-bbbbbbbbbbbb";
            let both = (rollout_in(&paths, both), both);
            std::fs::write(&both.0, text()).expect("rollout");
            std::fs::write(compressed::compressed_path(&both.0), compressed::compress(text().as_bytes())).expect("zst");

            let rows = list_codex_sessions(&paths).await;
            assert_eq!(rows.len(), 2, "one row per thread: {rows:?}");
            let row = rows.iter().find(|row| row.id == ID).expect("the compressed thread");
            assert_eq!(row.file_path, only_compressed.to_string_lossy());
            assert_eq!(row.title, "a week ago", "titled from its decoded head");
            assert_eq!(row.size_bytes, text().len() as u64);
            let found = find_codex_session(&paths, ID).await.expect("found by id");
            assert_eq!(found.file_path, row.file_path);
            let row = rows.iter().find(|row| row.id == both.1).expect("the other");
            assert_eq!(row.file_path, both.0.to_string_lossy());

            let ids = rollout_ids(&paths).await.expect("a corpus");
            assert_eq!(ids, HashSet::from([ID.to_string(), both.1.to_string()]));
            let usage = droppen_sessions::Transcripts::usage_files(&CodexSessions, &paths, 0.0).await;
            let mut usage: Vec<PathBuf> = usage.into_iter().map(|file| file.path).collect();
            usage.sort();
            let mut expected = vec![only_compressed, both.0];
            expected.sort();
            assert_eq!(usage, expected, "each rollout's usage counted once, by its plain path");
        }

        /// A symlinked rollout counts toward the usage, as it always has.
        #[cfg(unix)]
        #[tokio::test]
        async fn a_symlinked_rollout_still_counts_toward_the_usage() {
            let home = tempfile::tempdir().expect("tempdir");
            let paths = Paths::new(home.path().to_path_buf());
            let elsewhere = home.path().join("kept-elsewhere.jsonl");
            std::fs::write(&elsewhere, text()).expect("rollout");
            let link = rollout_in(&paths, ID);
            std::os::unix::fs::symlink(&elsewhere, &link).expect("symlink");
            let usage = droppen_sessions::Transcripts::usage_files(&CodexSessions, &paths, 0.0).await;
            assert_eq!(usage.into_iter().map(|file| file.path).collect::<Vec<_>>(), vec![link]);
        }
    }

    /// What Codex says to the user: the speech the attention clock, the unread
    /// count and the push read out of its rollouts ([`Transcripts::spoken_texts`]).
    /// The sessions core's own tests read a stand-in; these pin Codex's rules.
    mod speech {
        use super::*;
        use droppen_sessions::attention::derive::{echo, spoken, AssistantEcho};
        use droppen_sessions::attention::unread::{refresh, Ledger};
        use droppen_sessions::util::try_parse;
        use droppen_sessions::Transcripts;

        const FALLBACK: &str = "2026-01-01T09:59:59.000Z";

        fn codex_echo(tail: &[String]) -> Option<AssistantEcho> {
            echo(&CodexSessions, tail)
        }

        fn lines(raw: &[&str]) -> Vec<String> {
            raw.iter().map(|l| (*l).to_string()).collect()
        }

        fn at(n: u32) -> String {
            format!("2026-01-01T10:{:02}:{:02}.000Z", n / 60, n % 60)
        }

        fn write(dir: &Path, lines: &[String]) -> std::path::PathBuf {
            let path = dir.join("t.jsonl");
            let mut body = lines.join("\n");
            body.push('\n');
            std::fs::write(&path, body).expect("write");
            path
        }

        fn size(path: &Path) -> u64 {
            std::fs::metadata(path).expect("stat").len()
        }

        async fn ledger(reader: &dyn Transcripts, path: &Path, read_at: Option<&str>) -> Ledger {
            refresh(reader, path, None, size(path), read_at, FALLBACK).await.expect("a ledger")
        }

        #[test]
        fn a_transcript_with_no_assistant_text_has_no_clock() {
            let tail = lines(&[r#"{"type":"user","timestamp":"2026-01-01T00:00:00.000Z","message":{"content":[{"type":"text","text":"go"}]}}"#]);
            assert_eq!(codex_echo(&tail), None);
        }

        /// A codex wrapper is instructions, for the echo as for the count.
        #[test]
        fn a_codex_wrapper_is_not_speech_for_either_reader() {
            let tail = lines(&[
                r#"{"type":"response_item","timestamp":"2026-01-01T00:00:01.000Z","payload":{"type":"message","role":"assistant","content":[{"text":"real"}]}}"#,
                r#"{"type":"response_item","timestamp":"2026-01-01T00:00:02.000Z","payload":{"type":"message","role":"assistant","content":[{"text":"<environment_context>x</environment_context>"}]}}"#,
            ]);
            assert_eq!(codex_echo(&tail).expect("an echo").text, "real");
            assert_eq!(spoken(&CodexSessions, &try_parse(&tail[1]).expect("parses")), None);
        }

        #[test]
        fn codex_reads_assistant_messages_and_ignores_the_rest() {
            let tail = lines(&[
                r#"{"type":"response_item","timestamp":"2026-01-01T00:00:01.000Z","payload":{"type":"message","role":"assistant","content":[{"text":"the answer"}]}}"#,
                r#"{"type":"response_item","timestamp":"2026-01-01T00:00:02.000Z","payload":{"type":"reasoning","summary":[{"text":"thinking"}]}}"#,
                r#"{"type":"response_item","timestamp":"2026-01-01T00:00:03.000Z","payload":{"type":"function_call","name":"exec_command","arguments":"{}"}}"#,
                r#"{"type":"event_msg","timestamp":"2026-01-01T00:00:04.000Z","payload":{"type":"token_count"}}"#,
            ]);
            let echo = codex_echo(&tail).expect("an echo");
            assert_eq!(echo.at.as_deref(), Some("2026-01-01T00:00:01.000Z"));
            assert_eq!(echo.text, "the answer");
        }

        #[test]
        fn a_codex_user_message_is_not_the_assistant() {
            let tail = lines(&[
                r#"{"type":"response_item","timestamp":"2026-01-01T00:00:01.000Z","payload":{"type":"message","role":"assistant","content":[{"text":"mine"}]}}"#,
                r#"{"type":"response_item","timestamp":"2026-01-01T00:00:02.000Z","payload":{"type":"message","role":"user","content":[{"text":"yours"}]}}"#,
            ]);
            assert_eq!(codex_echo(&tail).expect("an echo").text, "mine");
        }


        #[tokio::test]
        async fn codex_counts_assistant_text_parts_only() {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = write(
                dir.path(),
                &[
                    format!(
                        r#"{{"type":"response_item","timestamp":"{}","payload":{{"type":"message","role":"user","content":[{{"text":"go"}}]}}}}"#,
                        at(0)
                    ),
                    format!(
                        r#"{{"type":"response_item","timestamp":"{}","payload":{{"type":"message","role":"assistant","content":[{{"type":"output_text","text":"the answer"}}]}}}}"#,
                        at(1)
                    ),
                    format!(
                        r#"{{"type":"response_item","timestamp":"{}","payload":{{"type":"reasoning","summary":[{{"text":"thinking"}}]}}}}"#,
                        at(2)
                    ),
                    format!(
                        r#"{{"type":"response_item","timestamp":"{}","payload":{{"type":"function_call","name":"exec_command","arguments":"{{}}"}}}}"#,
                        at(3)
                    ),
                    format!(
                        r#"{{"type":"event_msg","timestamp":"{}","payload":{{"type":"agent_message","message":"the answer"}}}}"#,
                        at(4)
                    ),
                    format!(
                        r#"{{"type":"response_item","timestamp":"{}","payload":{{"type":"message","role":"assistant","content":[{{"text":"<environment_context>x</environment_context>"}},{{"text":"more"}}]}}}}"#,
                        at(5)
                    ),
                ],
            );
            let ledger = ledger(&CodexSessions, &path, None).await;
            assert_eq!(ledger.stamps, vec![at(1), at(5)], "the event_msg echo and the wrapper are not messages");
            assert_eq!(ledger.count(Some(&at(1))), Some(1));
        }

    }

    /// Codex's token usage, one rollout entry at a time
    /// ([`Transcripts::usage_fold`]). The sessions core adds the folds up by day
    /// and model; these pin what each entry is.
    mod usage {
        use super::*;
        use droppen_sessions::Transcripts;
        use serde_json::json;

        /// What each entry of a literal rollout folds to, in order.
        fn folds(entries: Value) -> Vec<Option<TokenUsage>> {
            let mut fold = CodexSessions.usage_fold();
            entries
                .as_array()
                .expect("array")
                .iter()
                .map(|entry| fold.fold(entry.as_object().expect("object")))
                .collect()
        }

        fn tokens(date: &str, model: &str, [input, output, cache_read, cache_write]: [f64; 4]) -> Option<TokenUsage> {
            Some(TokenUsage {
                date: date.to_string(),
                model: model.to_string(),
                input,
                output,
                cache_read,
                cache_write,
            })
        }

        #[test]
        fn codex_usage_counts_per_turn_deltas_and_attributes_the_active_model() {
            let folded = folds(json!([
                { "type": "turn_context", "timestamp": "2026-07-22T02:00:00.000Z", "payload": { "model": "gpt-5.6-sol" } },
                {
                    "type": "event_msg",
                    "timestamp": "2026-07-22T02:01:00.000Z",
                    "payload": {
                        "type": "token_count",
                        "info": {
                            "total_token_usage": { "total_tokens": 9958 },
                            "last_token_usage": { "input_tokens": 9865, "cached_input_tokens": 7552, "output_tokens": 93 }
                        }
                    }
                },
                {
                    "type": "event_msg",
                    "timestamp": "2026-07-22T02:02:00.000Z",
                    "payload": {
                        "type": "token_count",
                        "info": {
                            "total_token_usage": { "total_tokens": 22391 },
                            "last_token_usage": { "input_tokens": 12395, "cached_input_tokens": 7552, "output_tokens": 38 }
                        }
                    }
                }
            ]));
            assert_eq!(
                folded,
                vec![
                    None,
                    // fresh input = input - cached: 9865-7552, then 12395-7552
                    tokens("2026-07-22", "gpt-5.6-sol", [2313.0, 93.0, 7552.0, 0.0]),
                    tokens("2026-07-22", "gpt-5.6-sol", [4843.0, 38.0, 7552.0, 0.0]),
                ]
            );
        }

        #[test]
        fn codex_usage_ignores_duplicate_token_count_reports() {
            let repeated = json!({
                "type": "event_msg",
                "timestamp": "2026-07-22T02:01:00.000Z",
                "payload": {
                    "type": "token_count",
                    "info": { "total_token_usage": { "total_tokens": 100 }, "last_token_usage": { "input_tokens": 100, "output_tokens": 0 } }
                }
            });
            let folded = folds(json!([repeated, repeated]));
            assert_eq!(folded, vec![tokens("2026-07-22", "codex", [100.0, 0.0, 0.0, 0.0]), None], "the default model until a turn_context is seen");
        }
    }

    fn session(lines: &[&str]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("s.jsonl");
        let mut file = std::fs::File::create(&path).expect("create");
        for line in lines {
            writeln!(file, "{line}").expect("write");
        }
        (dir, path)
    }

    /// The cumulative total is spend, not occupancy: this entry reports 24M
    /// against a 258k window, and reading it would peg the ring forever.
    #[tokio::test]
    async fn codex_reads_the_turn_not_the_running_total() {
        let (_dir, path) = session(&[
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"model_context_window":258400,"last_token_usage":{"input_tokens":202004,"cached_input_tokens":11008,"output_tokens":629},"total_token_usage":{"input_tokens":24141990,"total_tokens":24251793}}}}"#,
        ]);
        let usage = read_codex_context(&path).await.expect("a reading");
        assert_eq!(usage.tokens, 202_004);
        assert_eq!(usage.window, Some(258_400), "codex states its own window, so nothing is inferred");
    }

    #[tokio::test]
    async fn codex_without_a_stated_window_leaves_it_to_the_model_id() {
        let (_dir, path) = session(&[
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":1200,"output_tokens":10}}}}"#,
        ]);
        let usage = read_codex_context(&path).await.expect("a reading");
        assert_eq!(usage.tokens, 1_200);
        assert_eq!(usage.window, None);
    }

    /// The reading is looked for as far back as the context budget
    /// (`droppen_sessions::context::TAIL_BYTES`), further than this reader's own
    /// tail for discovery.
    #[tokio::test]
    async fn the_context_reading_is_found_further_back_than_the_discovery_tail() {
        let reading = r#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":1200,"output_tokens":10}}}}"#;
        let filler = format!(r#"{{"type":"event_msg","payload":{{"type":"agent_message","message":"{}"}}}}"#, "x".repeat(1000));
        let lines: Vec<&str> = std::iter::once(reading).chain(std::iter::repeat_n(filler.as_str(), 90)).collect();
        let (_dir, path) = session(&lines);
        let behind = std::fs::metadata(&path).expect("size").len() - reading.len() as u64;
        assert!(TAIL_BYTES < behind && behind < droppen_sessions::context::TAIL_BYTES, "{behind}");
        assert_eq!(read_codex_context(&path).await.map(|usage| usage.tokens), Some(1_200));
    }

    #[test]
    fn codex_file_citations_preserve_the_entire_quoted_path() {
        let path = "/Users/ada/Downloads/Garden/每周花园记录/outputs/种植计划汇总版_20260907-0913/种植计划（汇总版）.xlsx";
        let text = format!("生成汇总版：:codex-file-citation{{path=\"{path}\" purpose=\"output\"}}");
        assert_eq!(candidate_paths(&text, file_citations), vec![path]);
        let path = "/home/me/weekly reports/strategy (verified) {final}.xlsx";
        let text = format!(":codex-file-citation{{purpose=\"output\" path=\"{path}\"}}");
        assert_eq!(
            candidate_paths(&text, file_citations),
            vec![path],
            "quoted punctuation is not trimmed and fragments are not rediscovered"
        );
    }

    #[test]
    fn codex_file_citations_decode_escapes_and_deduplicate_normal_mentions() {
        let text = r#":codex-file-citation{path="/home/me/report \"final\".txt" purpose="output"} :codex-file-citation{path="/home/me/a.md"} `/home/me/a.md`"#;
        assert_eq!(candidate_paths(text, file_citations), vec!["/home/me/report \"final\".txt", "/home/me/a.md"]);
        assert_eq!(
            candidate_paths(r#":codex-file-citation{ path = "~/\u62a5\u544a.xlsx" }"#, file_citations),
            vec!["~/报告.xlsx"]
        );
    }

    #[test]
    fn malformed_or_ambiguous_file_citations_are_not_interpreted() {
        for text in [
            r#":codex-file-citation{path="a.md" path="b.md"}"#,
            r#":codex-file-citation{path="a.md"garbage}"#,
            r#":codex-file-citation{purpose="path=a.md"}"#,
            r#":codex-file-citation{path="a.md""#,
            r#":codex-file-citation{path="bad\q.txt"}"#,
            r#":codex-file-citation{path="bad\u0000.txt"}"#,
            r#":codex-file-citation{path=""}"#,
        ] {
            assert!(file_citations(text).is_empty(), "{text}");
        }
    }

    #[tokio::test]
    async fn citations_use_the_same_existence_boundary_budget_and_deduplication() {
        let home = tempfile::tempdir().unwrap();
        let outside = tempfile::NamedTempFile::new().unwrap();
        let real = home.path().join("综合策略 (核查版).xlsx");
        std::fs::write(&real, b"PK\0test").unwrap();
        let reference = format!(
            ":codex-file-citation{{path={} purpose=\"output\"}}",
            serde_json::to_string(&real.to_string_lossy()).unwrap()
        );
        let missing = ":codex-file-citation{path=\"missing.xlsx\" purpose=\"output\"}";
        let forbidden = format!(":codex-file-citation{{path=\"{}\"}}", outside.path().display());
        let mut items = vec![
            make_item(
                Role::Assistant,
                ItemKind::Text,
                &format!("生成：{reference} {reference} {missing} {forbidden}"),
                None,
            ),
            make_item(Role::User, ItemKind::Text, &reference, None),
            make_item(Role::Assistant, ItemKind::Thinking, &reference, None),
        ];
        annotate_mentioned_files(home.path(), &mut items, home.path().to_str(), file_citations).await;
        let files = items[0].files.as_ref().unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, real.to_string_lossy());
        assert_eq!(files[0].name, "综合策略 (核查版).xlsx");
        assert!(
            !items[0].text.contains(&reference),
            "a verified citation becomes a readable label, not raw internal markup"
        );
        assert!(items[0].text.contains(missing), "a missing reference is not silently hidden");
        assert!(items[0].text.contains(&forbidden), "an inaccessible reference is not silently hidden");
        assert_eq!(items[1].text, reference);
        assert!(items[1].files.is_none());
        assert!(items[2].files.is_none());
        annotate_mentioned_files(home.path(), &mut items, home.path().to_str(), file_citations).await;
        assert_eq!(
            items[0].files.as_ref().unwrap().len(),
            1,
            "reannotation does not duplicate existing chips"
        );
    }

    #[tokio::test]
    async fn over_budget_citations_keep_their_visible_reference() {
        let home = tempfile::tempdir().unwrap();
        let mut references = Vec::new();
        for n in 0..MAX_FILES_PER_ITEM + 1 {
            std::fs::write(home.path().join(format!("报告 {n}.txt")), "hi").unwrap();
            references.push(format!(":codex-file-citation{{path=\"报告 {n}.txt\"}}"));
        }
        let mut items = vec![make_item(Role::Assistant, ItemKind::Text, &references.join("\n"), None)];
        annotate_mentioned_files(home.path(), &mut items, home.path().to_str(), file_citations).await;
        assert_eq!(items[0].files.as_ref().unwrap().len(), MAX_FILES_PER_ITEM);
        assert!(items[0].text.contains(references.last().unwrap()));
    }

    /// Codex's parse hands its own directive to the crate: a file a message
    /// cites becomes a chip, and the directive its label.
    #[tokio::test]
    async fn a_file_a_codex_message_cites_becomes_a_chip() {
        let text = r#"wrote :codex-file-citation{path="~/report.txt" purpose="output"}"#;
        let line = serde_json::json!({"type": "response_item", "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": text}]}});
        let (dir, path) = rollout(&[&line.to_string()]);
        std::fs::write(dir.path().join("report.txt"), "hi").expect("write");
        let items = parse_codex_transcript(&Paths::new(dir.path().to_path_buf()), &path).await.expect("parse");
        let files: Vec<&str> = items[0].files.iter().flatten().map(|file| file.name.as_str()).collect();
        assert_eq!(files, ["report.txt"]);
        assert_eq!(items[0].text, r"wrote report\.txt");
    }

    /// A citation becomes its label only while its file exists, so a file
    /// created or deleted between two parses changes the message's text as
    /// well as its chip. Neither moves a fingerprint.
    #[tokio::test]
    async fn a_cited_file_created_or_deleted_between_parses_changes_no_fingerprint() {
        let text = r#"wrote :codex-file-citation{path="~/report.txt" purpose="output"}"#;
        let lines = [
            serde_json::json!({"type": "response_item", "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": text}]}}),
            serde_json::json!({"type": "response_item", "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "anything else?"}]}}),
        ]
        .map(|line| line.to_string());
        let (dir, path) = rollout(&lines.each_ref().map(String::as_str));
        let paths = Paths::new(dir.path().to_path_buf());
        let chain = |items: &[TranscriptItem]| droppen_sessions::loader::fingerprint_chain(&path, items);

        let absent = parse_codex_transcript(&paths, &path).await.expect("parse");
        assert_eq!((absent[0].text.as_str(), absent[0].files.is_none()), (text, true));
        std::fs::write(dir.path().join("report.txt"), "hi").expect("write");
        let created = parse_codex_transcript(&paths, &path).await.expect("parse");
        assert_eq!(created[0].text, r"wrote report\.txt");
        assert!(created[0].files.is_some());
        std::fs::remove_file(dir.path().join("report.txt")).expect("remove");
        let deleted = parse_codex_transcript(&paths, &path).await.expect("parse");
        assert_eq!((deleted[0].text.as_str(), deleted[0].files.is_none()), (text, true));

        assert_eq!(chain(&created), chain(&absent));
        assert_eq!(chain(&deleted), chain(&absent));
    }

    #[tokio::test]
    async fn codex_is_archived_checks_state_db_and_archived_sessions_dir() {
        use droppen_sessions::Transcripts;

        let home = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(home.path().to_path_buf());
        let db_path = CodexHome::of(&paths).state_db();
        std::fs::create_dir_all(db_path.parent().unwrap()).expect("codex dir");

        let archived_id = "11111111-2222-4333-8444-555555555555";
        let active_id = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";

        // Without state DB, fallback checks ~/.codex/archived_sessions.
        let archived_dir = paths.codex_dir().join("archived_sessions");
        std::fs::create_dir_all(&archived_dir).expect("archived_sessions dir");
        std::fs::write(archived_dir.join(format!("rollout-2026-05-01T00-00-00-{archived_id}.jsonl")), "{}\n")
            .expect("archived rollout");
        assert!(CodexSessions.is_archived(&paths, archived_id).await);
        assert!(!CodexSessions.is_archived(&paths, active_id).await);

        // With state DB present, `archived = 1` vs `archived = 0` is authoritative.
        let connection = rusqlite::Connection::open(&db_path).expect("state db");
        connection
            .execute_batch(
                "CREATE TABLE threads (
                    id TEXT PRIMARY KEY,
                    rollout_path TEXT, archived INTEGER, source TEXT, created_at INTEGER,
                    updated_at INTEGER, cwd TEXT, title TEXT, first_user_message TEXT,
                    cli_version TEXT, agent_nickname TEXT, agent_role TEXT
                );",
            )
            .expect("schema");
        connection
            .execute(
                "INSERT INTO threads (id, archived, source) VALUES (?, 1, 'cli'), (?, 0, 'cli')",
                rusqlite::params![archived_id, active_id],
            )
            .expect("insert");
        assert!(CodexSessions.is_archived(&paths, archived_id).await);
        assert!(!CodexSessions.is_archived(&paths, active_id).await);
        assert!(!CodexSessions.is_archived(&paths, "../escape").await);
    }

    #[tokio::test]
    async fn codex_disk_presence_treats_fs_errors_as_present() {
        use droppen_sessions::{DiskPresence, Transcripts};

        let home = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(home.path().to_path_buf());
        let active_id = "11111111-2222-4333-8444-555555555555";
        let archived_id = "22222222-3333-4444-8555-666666666666";
        let db_err_id = "33333333-4444-4555-8666-777777777777";
        let gone_id = "44444444-5555-4666-8777-888888888888";

        let day_dir = paths.codex_sessions().join("2026").join("05").join("09");
        std::fs::create_dir_all(&day_dir).expect("sessions dir");
        std::fs::write(day_dir.join(format!("rollout-2026-05-09T00-00-00-{active_id}.jsonl")), "{}\n")
            .expect("active rollout");

        // Replace `archived_sessions` with a regular file -> `ENOTDIR` even as UID 0.
        let archived_dir = paths.codex_dir().join("archived_sessions");
        std::fs::write(&archived_dir, "not-a-directory").expect("broken archived_sessions");

        assert_eq!(
            CodexSessions.transcript_disk_presence(&paths, active_id).await,
            DiskPresence::Present,
            "active rollout found in sessions/ still reports Present"
        );
        assert_eq!(
            CodexSessions.transcript_disk_presence(&paths, gone_id).await,
            DiskPresence::Error,
            "I/O error on archived_sessions must report Error, never Missing"
        );

        // Fix `archived_sessions` into a real directory containing an archived `.jsonl.zst`.
        std::fs::remove_file(&archived_dir).expect("remove broken file");
        std::fs::create_dir_all(&archived_dir).expect("archived dir");
        std::fs::write(
            archived_dir.join(format!("rollout-2026-05-01T00-00-00-{archived_id}.jsonl.zst")),
            b"zst",
        )
        .expect("archived compressed rollout");

        // Also seed `state_5.sqlite` pointing `db_err_id` at a path through a regular file
        // (`ENOTDIR` on `compressed::locate`) to verify DB rollout stat errors report `Error`.
        let blocker = paths.codex_dir().join("not-a-dir-blocker");
        std::fs::write(&blocker, "file").expect("blocker");
        let db_path = CodexHome::of(&paths).state_db();
        let connection = rusqlite::Connection::open(&db_path).expect("state db");
        connection
            .execute_batch(
                "CREATE TABLE threads (
                    id TEXT PRIMARY KEY,
                    rollout_path TEXT, archived INTEGER, source TEXT, created_at INTEGER,
                    updated_at INTEGER, cwd TEXT, title TEXT, first_user_message TEXT,
                    cli_version TEXT, agent_nickname TEXT, agent_role TEXT
                );",
            )
            .expect("schema");
        connection
            .execute(
                "INSERT INTO threads (id, rollout_path, archived, source) VALUES (?, ?, 0, 'cli')",
                rusqlite::params![db_err_id, blocker.join("rollout.jsonl").to_string_lossy().to_string()],
            )
            .expect("insert");

        assert_eq!(CodexSessions.transcript_disk_presence(&paths, active_id).await, DiskPresence::Present);
        assert_eq!(CodexSessions.transcript_disk_presence(&paths, archived_id).await, DiskPresence::Present);
        assert_eq!(CodexSessions.transcript_disk_presence(&paths, db_err_id).await, DiskPresence::Error);
        assert_eq!(CodexSessions.transcript_disk_presence(&paths, gone_id).await, DiskPresence::Missing);
    }

    #[tokio::test]
    async fn codex_subagent_guard_is_fail_closed_and_discovers_latest_state_db() {
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let active_rollout_content = format!(
            "{{\"timestamp\":\"2026-01-01T00:00:00Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_started\"}}}}\n"
        );
        let completed_rollout_content = format!(
            "{{\"timestamp\":\"2026-01-01T00:00:00Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_complete\"}}}}\n"
        );

        // 1. Corrupt state_5.sqlite -> Err (fail-closed).
        {
            let home = tempfile::tempdir().expect("tempdir");
            let paths = Paths::new(home.path().to_path_buf());
            std::fs::create_dir_all(paths.codex_dir()).unwrap();
            std::fs::write(paths.codex_dir().join("state_5.sqlite"), b"not a valid sqlite database").unwrap();
            let res = has_active_subagent_threads(&paths, "parent-1").await;
            assert!(res.is_err(), "corrupt state_5.sqlite must fail-closed (Err): {res:?}");
        }

        // 2. Missing `thread_spawn_edges` table -> Ok(false).
        {
            let home = tempfile::tempdir().expect("tempdir");
            let paths = Paths::new(home.path().to_path_buf());
            std::fs::create_dir_all(paths.codex_dir()).unwrap();
            let conn = rusqlite::Connection::open(paths.codex_dir().join("state_5.sqlite")).unwrap();
            conn.execute_batch("CREATE TABLE threads (id TEXT PRIMARY KEY, archived INTEGER);").unwrap();
            let res = has_active_subagent_threads(&paths, "parent-1").await;
            assert_eq!(res, Ok(false), "older schema without thread_spawn_edges must report Ok(false)");
        }

        // 3. Row conversion failure (NULL child_thread_id where TEXT is expected) -> Err (fail-closed).
        {
            let home = tempfile::tempdir().expect("tempdir");
            let paths = Paths::new(home.path().to_path_buf());
            std::fs::create_dir_all(paths.codex_dir()).unwrap();
            let conn = rusqlite::Connection::open(paths.codex_dir().join("state_5.sqlite")).unwrap();
            conn.execute_batch(
                "CREATE TABLE threads (id TEXT, rollout_path TEXT, archived INTEGER, updated_at INTEGER, updated_at_ms INTEGER, agent_nickname TEXT, agent_role TEXT, title TEXT);
                 CREATE TABLE thread_spawn_edges (parent_thread_id TEXT, child_thread_id TEXT);
                 INSERT INTO threads (id, rollout_path, archived, updated_at, updated_at_ms) VALUES ('c1', '/tmp/x', 0, 1, NULL);
                 INSERT INTO thread_spawn_edges (parent_thread_id, child_thread_id) VALUES ('parent-1', NULL);",
            )
            .unwrap();
            // Also test wrong column type on joined row (`id` NULL via `LEFT JOIN` or NULL rollout_path):
            let conn2 = rusqlite::Connection::open(paths.codex_dir().join("state_6.sqlite")).unwrap();
            conn2
                .execute_batch(
                    "CREATE TABLE threads (id TEXT, rollout_path TEXT, archived INTEGER, updated_at INTEGER, updated_at_ms INTEGER, agent_nickname TEXT, agent_role TEXT, title TEXT);
                     CREATE TABLE thread_spawn_edges (parent_thread_id TEXT, child_thread_id TEXT);
                     INSERT INTO threads (id, rollout_path, archived, updated_at, updated_at_ms) VALUES ('c1', NULL, 0, 'bad-int', NULL);
                     INSERT INTO thread_spawn_edges (parent_thread_id, child_thread_id) VALUES ('parent-1', 'c1');",
                )
                .unwrap();
            let res = has_active_subagent_threads(&paths, "parent-1").await;
            assert!(res.is_err(), "row conversion error in state_6.sqlite must fail-closed (Err): {res:?}");
        }

        // 4. Higher-numbered `state_6.sqlite` wins over `state_5.sqlite`, sidecar `-wal`/`-shm`
        //    files are ignored, depth 8 active child is detected, depth 9 is capped, and cycles terminate.
        {
            let home = tempfile::tempdir().expect("tempdir");
            let paths = Paths::new(home.path().to_path_buf());
            std::fs::create_dir_all(paths.codex_dir()).unwrap();

            // Older state_5.sqlite has NO active edges.
            let c5 = rusqlite::Connection::open(paths.codex_dir().join("state_5.sqlite")).unwrap();
            c5.execute_batch(
                "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT, archived INTEGER, updated_at INTEGER, updated_at_ms INTEGER, agent_nickname TEXT, agent_role TEXT, title TEXT);
                 CREATE TABLE thread_spawn_edges (parent_thread_id TEXT, child_thread_id TEXT);",
            )
            .unwrap();
            // Sidecars must be ignored when scanning.
            std::fs::write(paths.codex_dir().join("state_6.sqlite-wal"), b"").unwrap();
            std::fs::write(paths.codex_dir().join("state_6.sqlite-shm"), b"").unwrap();

            let active_rollout = home.path().join("active.jsonl");
            let done_rollout = home.path().join("done.jsonl");
            std::fs::write(&active_rollout, &active_rollout_content).unwrap();
            std::fs::write(&done_rollout, &completed_rollout_content).unwrap();

            let c6 = rusqlite::Connection::open(paths.codex_dir().join("state_6.sqlite")).unwrap();
            c6.execute_batch(
                "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT, archived INTEGER, updated_at INTEGER, updated_at_ms INTEGER, agent_nickname TEXT, agent_role TEXT, title TEXT);
                 CREATE TABLE thread_spawn_edges (parent_thread_id TEXT, child_thread_id TEXT);",
            )
            .unwrap();

            // Build chain root -> n1 -> ... -> n8 (active) -> n9 (active)
            let mut insert_thread = c6
                .prepare("INSERT INTO threads (id, rollout_path, archived, updated_at, updated_at_ms) VALUES (?1, ?2, 0, ?3, NULL)")
                .unwrap();
            let mut insert_edge = c6
                .prepare("INSERT INTO thread_spawn_edges (parent_thread_id, child_thread_id) VALUES (?1, ?2)")
                .unwrap();

            for i in 1..=9 {
                let id = format!("n{i}");
                let rp = if i == 8 { &active_rollout } else { &done_rollout };
                insert_thread
                    .execute(rusqlite::params![id, rp.to_string_lossy().to_string(), now_secs])
                    .unwrap();
                let parent = if i == 1 { "root-8".to_string() } else { format!("n{}", i - 1) };
                insert_edge.execute(rusqlite::params![parent, id]).unwrap();
            }
            // Cycle: cyc-a -> cyc-b -> cyc-a (both completed)
            insert_thread
                .execute(rusqlite::params!["cyc-a", done_rollout.to_string_lossy().to_string(), now_secs])
                .unwrap();
            insert_thread
                .execute(rusqlite::params!["cyc-b", done_rollout.to_string_lossy().to_string(), now_secs])
                .unwrap();
            insert_edge.execute(rusqlite::params!["cyc-a", "cyc-b"]).unwrap();
            insert_edge.execute(rusqlite::params!["cyc-b", "cyc-a"]).unwrap();

            // Depth-9 only chain: deep-0 -> d1..d8 (done) -> d9 (active)
            for i in 1..=9 {
                let id = format!("d{i}");
                let rp = if i == 9 { &active_rollout } else { &done_rollout };
                insert_thread
                    .execute(rusqlite::params![id, rp.to_string_lossy().to_string(), now_secs])
                    .unwrap();
                let parent = if i == 1 { "root-9".to_string() } else { format!("d{}", i - 1) };
                insert_edge.execute(rusqlite::params![parent, id]).unwrap();
            }
            drop(insert_thread);
            drop(insert_edge);
            drop(c6);

            assert_eq!(
                has_active_subagent_threads(&paths, "root-8").await,
                Ok(true),
                "state_6.sqlite active subagent at depth 8 must block idle exit"
            );
            assert_eq!(
                has_active_subagent_threads(&paths, "root-9").await,
                Ok(false),
                "depth 9 exceeds max depth 8 and returns Ok(false)"
            );
            assert_eq!(
                has_active_subagent_threads(&paths, "cyc-a").await,
                Ok(false),
                "cycle in thread_spawn_edges must terminate cleanly"
            );
        }
    }
}
