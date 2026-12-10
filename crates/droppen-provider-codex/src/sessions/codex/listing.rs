//! Codex session discovery, rollout metadata caching, ownership overlays,
//! and session summary construction.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use droppen_base::time::{iso8601, mtime_ms};
use droppen_http::openapi_ext::Nullable;
use droppen_instance::paths::Paths;
use droppen_sessions::compressed;
use droppen_sessions::util::{read_head_lines, title_line, try_parse, FileCache};
use droppen_sessions::{owned_sessions, SessionActivity, SessionScope, SessionStatus, SessionSummary, Source};
use serde_json::Value;

use super::super::codex_claims::{Claims, Verdict};
use super::state_db::{list_from_state_db, query_spawned_thread_row, query_thread_archived, query_thread_rollout_path, query_thread_row, ThreadRow};
use super::{codex_status, id_from_file_name, is_wrapper_text, CodexHome, CACHE_MAX};

/// The first `session_meta` line can exceed 100 KiB (embedded base instructions).
const HEAD_BYTES: usize = 512 * 1024;

/// Apply the inferred status to a freshly built summary.
pub(super) async fn with_codex_status(mut summary: SessionSummary, updated_ms: i64) -> SessionSummary {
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
pub(super) struct FileMeta {
    pub(super) id: String,
    pub(super) file_path: PathBuf,
    pub(super) cwd: Option<String>,
    pub(super) title_fallback: Option<String>,
    pub(super) updated_ms: i64,
    pub(super) updated_at: String,
    pub(super) created_at: String,
    pub(super) size_bytes: u64,
}

/// The near tier: what this process has already read, keyed by rollout path.
/// Behind it is [`droppen_sessions::index`], which remembers the same thing across a
/// restart.
pub(super) static META_CACHE: LazyLock<FileCache<FileMeta>> = LazyLock::new(|| FileCache::new(CACHE_MAX));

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

/// Read a rollout file's head for its working directory and a fallback title.
///
/// `file_path` is the rollout's plain path, in whichever form it is on disk: a
/// compressed one's head is decoded. Both tiers key it by that path, the length
/// of its text and its mtime, which a change of form leaves as they were.
pub(super) async fn file_meta(file_path: &Path, id: &str) -> std::io::Result<FileMeta> {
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

pub(super) async fn is_codex_archived(paths: &Paths, id: &str) -> bool {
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
pub(super) fn meta_to_summary(meta: &FileMeta, names: &HashMap<String, String>) -> SessionSummary {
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
    let rows = CodexHome::of(paths).on_state_db(|db| list_from_state_db(db, false)).await.flatten();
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

/// Every visible (`archived = false`) or archived (`archived = true`) Codex
/// session still present on disk, preferring the state database.
async fn list_codex_sessions_by_archive(paths: &Paths, archived: bool) -> Vec<SessionSummary> {
    // Names the index that [`file_meta`] writes into; see
    // [`droppen_sessions::index::current`] for why it is not an argument.
    droppen_sessions::index::install(paths);
    let rows = CodexHome::of(paths)
        .on_state_db(move |db| list_from_state_db(db, archived))
        .await
        .flatten();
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
        None => {
            let dir = if archived {
                paths.codex_dir().join("archived_sessions")
            } else {
                paths.codex_sessions()
            };
            list_by_scanning_dir(paths, &dir).await
        }
    };

    summaries.finish(paths, Claims::all(paths).await).await;
    summaries
}

/// Every visible Codex session, preferring the state database.
pub async fn list_codex_sessions(paths: &Paths) -> Vec<SessionSummary> {
    list_codex_sessions_by_archive(paths, false).await
}

/// Every archived Codex session still present on disk, preferring the state database.
pub async fn list_archived_codex_sessions(paths: &Paths) -> Vec<SessionSummary> {
    list_codex_sessions_by_archive(paths, true).await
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
/// [`super::super::codex_claims::prune`], the only caller.
pub(in crate::sessions) async fn rollout_ids(paths: &Paths) -> Option<HashSet<String>> {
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
/// the one place the three-way verdict of [`super::super::codex_claims`] has to be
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

/// Locate a Codex thread's rollout file (plain path, matching how every
/// Codex reader names rollouts), whether active or archived, without exposing
/// threads owned by a sibling instance or mutating summary caches.
pub(super) async fn find_codex_session_file_including_archived(paths: &Paths, id: &str) -> Option<PathBuf> {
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

    let summary = match home
        .on_state_db({
            let id = id.to_string();
            move |db| query_thread_row(db, &id)
        })
        .await
        .flatten()
    {
        // Archived, a subagent thread, or unknown: stay hidden — unless it is a
        // thread a conversation delegated, which opens from its parent's tree.
        Some(None) => {
            let (row, parent_id) = home
                .on_state_db({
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
