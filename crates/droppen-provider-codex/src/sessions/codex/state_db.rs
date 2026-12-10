//! Codex SQLite state-database discovery, thread queries, disk presence probes,
//! and delegated subagent thread resolution.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, SystemTime};

use droppen_base::time::{iso8601, mtime_ms};
use droppen_http::openapi_ext::Nullable;
use droppen_instance::paths::Paths;
use droppen_sessions::children::{ReadMarksExt, SessionChild, SessionChildKind, SessionChildStatus, SpawnOrderExt};
use droppen_sessions::compressed;
use droppen_sessions::util::{read_tail_lines, title_line, try_parse, BoundedMap, FileCache};
use droppen_sessions::{SessionStatus, Source};
use serde_json::Value;

use super::{codex_status, id_from_file_name, CodexHome, CACHE_MAX, TAIL_BYTES};

/// Cache of `(codex_dir_mtime_ms -> latest_state_db result)` so repeated state
/// DB queries do not rescan `~/.codex` on every call when the directory has not
/// changed.
static STATE_DB_CACHE: LazyLock<BoundedMap<PathBuf, (f64, Result<Option<PathBuf>, String>)>> =
    LazyLock::new(|| BoundedMap::new(64));

impl CodexHome {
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
}

/// One visible row of the `threads` table.
#[derive(Debug, Clone)]
pub(super) struct ThreadRow {
    pub(super) id: String,
    pub(super) title: Option<String>,
    pub(super) first_user_message: Option<String>,
    pub(super) cwd: Option<String>,
    pub(super) git_branch: Option<String>,
    pub(super) updated_at: i64,
    pub(super) updated_at_ms: Option<i64>,
    pub(super) rollout_path: String,
    pub(super) created_at: i64,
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
fn open_state_db_strict(db: &Path) -> Result<rusqlite::Connection, String> {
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

/// Every visible (`archived = false`) or archived (`archived = true`) thread,
/// newest first, or `None` when the database is missing or incompatible.
pub(super) fn list_from_state_db(db: &Path, archived: bool) -> Option<Vec<ThreadRow>> {
    let connection = open_state_db(db)?;
    let cmp = if archived { "!=" } else { "=" };
    let mut statement = connection
        .prepare(&format!(
            "{THREAD_COLUMNS} WHERE archived {cmp} 0 AND source NOT LIKE '{{%' ORDER BY updated_at DESC"
        ))
        .ok()?;
    let rows = statement.query_map([], read_thread_row).ok()?;
    Some(rows.filter_map(Result::ok).collect())
}

/// `None` means the database is unavailable (fall back to scanning); `Some(None)`
/// means the thread exists but must stay hidden, or is simply unknown.
pub(super) fn query_thread_row(db: &Path, id: &str) -> Option<Option<ThreadRow>> {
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
pub(super) fn query_thread_archived(db: &Path, id: &str) -> Option<bool> {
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
pub(super) fn query_thread_rollout_path(db: &Path, id: &str) -> Option<Option<String>> {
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
pub(super) async fn codex_disk_presence(paths: &Paths, id: &str) -> droppen_sessions::DiskPresence {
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

/// A delegated subagent thread: a row of Codex's `thread_spawn_edges`, joined
/// to the thread it names.
///
/// The edge table is the parent link Codex itself keeps. A thread whose
/// `source` says subagent but which has no edge — Codex's own guardian review,
/// which no conversation delegated — is not one of these, and stays hidden.
#[derive(Debug, Clone)]
pub(super) struct SpawnedThread {
    id: String,
    pub(super) parent_id: String,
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
pub(super) async fn spawned_threads(paths: &Paths) -> Vec<SpawnedThread> {
    CodexHome::of(paths).on_state_db(spawned_threads_from_state_db).await.flatten().unwrap_or_default()
}

/// Whether each subagent rollout's last turn failed, by the file and its
/// mtime and size: the list asks of every subagent thread on every pass, and a
/// rollout Codex compressed would otherwise be decoded whole each time to
/// answer what a file that does not change says. Backed by
/// [`droppen_sessions::index`] so the first relist after a boot does not have
/// to decode every compressed subagent rollout again either.
pub(super) static FAILED: LazyLock<FileCache<bool>> = LazyLock::new(|| FileCache::new(CACHE_MAX));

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
pub(super) async fn codex_children(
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
pub(super) fn query_spawned_thread_row(db: &Path, id: &str) -> Option<(ThreadRow, String)> {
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
    pub(super) async fn on_state_db<T: Send + 'static>(&self, query: impl FnOnce(&Path) -> T + Send + 'static) -> Option<T> {
        let home = self.clone();
        tokio::task::spawn_blocking(move || {
            let db = home.state_db();
            query(&db)
        })
        .await
        .ok()
    }
}
