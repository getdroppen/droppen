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
    date_of, is_jsonl, make_item, num, read_head_lines, read_tail_lines, title_line, try_parse, BoundedMap, FileCache, ItemKind, Role,
    TranscriptItem,
};
use droppen_sessions::{owned_sessions, CliChoice, SessionActivity, SessionScope, SessionStatus, SessionSummary, Source};
use droppen_http::openapi_ext::Nullable;

/// Cache of `(codex_dir_mtime_ms -> latest_state_db result)` so repeated state
/// DB queries do not rescan `~/.codex` on every call when the directory has not
/// changed.
static STATE_DB_CACHE: LazyLock<BoundedMap<PathBuf, (f64, Result<Option<PathBuf>, String>)>> =
    LazyLock::new(|| BoundedMap::new(64));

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
        let dir_mtime = match std::fs::metadata(&self.0) {
            Ok(meta) => Some(mtime_ms(&meta)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => None,
        };
        if let Some(mtime) = dir_mtime {
            if let Some((cached_mtime, cached)) = STATE_DB_CACHE.get(&self.0) {
                if cached_mtime == mtime {
                    return cached;
                }
            }
        }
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
        let result = if let Some((_, path)) = best {
            Ok(Some(path))
        } else if let Some(other) = unrecognized_state_file {
            Err(format!("unrecognized codex state database file: {other}"))
        } else {
            Ok(None)
        };
        if let Some(mtime) = dir_mtime {
            STATE_DB_CACHE.insert(self.0.clone(), (mtime, result.clone()));
        }
        result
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

const SPAWNED_THREADS_SQL: &str = "SELECT t.id, e.parent_thread_id, t.agent_nickname, t.agent_role, t.title, t.rollout_path, t.updated_at, t.updated_at_ms \
     FROM thread_spawn_edges e JOIN threads t ON t.id = e.child_thread_id WHERE t.archived = 0";

fn spawned_thread_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SpawnedThread> {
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
}

/// The parent of every delegated subagent thread, or nothing without the
/// tables: an older Codex, or no Codex at all.
fn spawned_threads_from_state_db(db: &Path) -> Option<Vec<SpawnedThread>> {
    let connection = open_state_db(db)?;
    let mut statement = connection.prepare(SPAWNED_THREADS_SQL).ok()?;
    let rows = statement.query_map([], spawned_thread_row).ok()?;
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
    let mut statement = match connection.prepare(SPAWNED_THREADS_SQL) {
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
        .query_map([], spawned_thread_row)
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
    /// SQLite is a blocking API, and discovering `state_<N>.sqlite` touches the
    /// filesystem, so both run inside `spawn_blocking`.
    async fn on_state_db<T: Send + 'static>(&self, query: impl FnOnce(&Path) -> T + Send + 'static) -> Option<T> {
        let home = self.clone();
        tokio::task::spawn_blocking(move || {
            let db = home.state_db();
            query(&db)
        })
        .await
        .ok()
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

/// Lightweight count of visible non-archived Codex sessions, skipping tail
/// status scans, content-length decompression, and custom-title overlays.
pub async fn count_codex_sessions(paths: &Paths) -> usize {
    let rows = CodexHome::of(paths).on_state_db(list_from_state_db).await.flatten();
    let claims = Claims::all(paths).await;
    let owned = owned_sessions::read(paths).await;
    let me = paths.instance();
    match rows {
        Some(rows) => {
            let mut count = 0usize;
            for row in rows {
                if matches!(claims.verdict(me, &row.id, owned.contains(Source::Codex, &row.id)), Verdict::Hidden) {
                    continue;
                }
                if compressed::locate(Path::new(&row.rollout_path)).await.is_ok() {
                    count += 1;
                }
            }
            count
        }
        None => {
            let files = collect_session_files(&paths.codex_sessions()).await;
            let mut count = 0usize;
            for (name, _) in files {
                let Some(id) = id_from_file_name(&name) else { continue };
                if !matches!(claims.verdict(me, &id, owned.contains(Source::Codex, &id)), Verdict::Hidden) {
                    count += 1;
                }
            }
            count
        }
    }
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
mod tests;
