//! Shared ACP JSONL transcript format: records, translation of ACP updates,
//! parsing into [`TranscriptItem`]s, and header/choice/context reading.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use droppen_base::time::{iso8601, mtime_ms};
use droppen_http::openapi_ext::Nullable;
use droppen_instance::identity::ServerId;
use droppen_instance::paths::Paths;
use droppen_sessions::context::ContextUsage;
#[cfg(doc)]
use droppen_sessions::util::TranscriptItem;
use droppen_sessions::util::{read_head_lines, read_tail_lines, title_line, try_parse, FileCache, ItemKind, Role};
use droppen_sessions::{Purged, SessionActivity, SessionScope, SessionStatus, SessionSummary, Source};
use futures_util::future::BoxFuture;
use serde_json::{Map, Value};

mod parse;
mod translate;

pub use parse::{parse_lines, parse_transcript, spoken_texts, tool_name, AcpResumable};
pub use translate::{Record, Translator};

/// How much of a transcript's start is read for its working directory and title.
pub const HEAD_BYTES: usize = 64 * 1024;

/// Whether `id` can name a session: only the ids that cannot leave the
/// directory are let near a path.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// What a transcript's `session` record says about the session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Header {
    /// The id the agent gave the session; what it is reopened and spoken to by.
    pub agent_session_id: Option<String>,
    /// Where it runs.
    pub cwd: Option<String>,
}

/// The `session` record of a transcript, if it has one.
pub async fn read_header(file_path: &Path) -> Option<Header> {
    let head = read_head_lines(file_path, HEAD_BYTES).await.ok()?;
    head.iter().filter_map(|line| try_parse(line)).find_map(|entry| {
        if entry.get("type").and_then(Value::as_str) != Some("session") {
            return None;
        }
        let field = |key: &str| entry.get(key).and_then(Value::as_str).map(str::to_owned);
        Some(Header {
            agent_session_id: field("agentSessionId").filter(|id| valid_id(id)),
            cwd: field("cwd"),
        })
    })
}

/// The latest `agentSessionId` recorded for a session (preferring any newer
/// `session_switch` record appended after an account rotation over the initial
/// `session` header), alongside its original `cwd`.
pub async fn read_latest_header(file_path: &Path) -> Option<Header> {
    let mut header = read_header(file_path).await?;
    if let Some(next_id) = latest_switch(file_path).await {
        header.agent_session_id = Some(next_id);
    }
    Some(header)
}

const SWITCHES_MAX: usize = 256;

/// How far each transcript has been read for [`latest_switch`], and what it said.
static SWITCHES: LazyLock<droppen_sessions::util::BoundedMap<PathBuf, (u64, Option<String>)>> =
    LazyLock::new(|| droppen_sessions::util::BoundedMap::new(SWITCHES_MAX));

/// The `agentSessionId` the newest `session_switch` record names, however
/// far from the end it is: a session goes on for megabytes after a switch,
/// and the id it then reopens with is that one, not the header's.
///
/// The first ask reads the file back to front until it finds one, the whole
/// file when there is none, a chunk at a time ([`BackwardLines`]); later asks
/// read only what was appended since, with [`CHOICE_OVERLAP`] for a line still
/// being written then. A read that fails is not remembered.
///
/// [`BackwardLines`]: droppen_sessions::util::BackwardLines
async fn latest_switch(file_path: &Path) -> Option<String> {
    let len = tokio::fs::metadata(file_path).await.ok()?.len();
    let known = SWITCHES.get(file_path).filter(|(read, _)| *read <= len);
    if let Some((read, id)) = &known {
        if *read == len {
            return id.clone();
        }
    }
    let budget = known.as_ref().map_or(u64::MAX, |(read, _)| len - read + CHOICE_OVERLAP);
    let mut lines = droppen_sessions::util::BackwardLines::open_until(file_path, len, budget).await.ok()?;
    let newest = loop {
        match lines.next_line().await {
            Ok(Some(line)) if line.contains("\"session_switch\"") => {
                if let Some(id) = try_parse(&line).as_ref().and_then(switched_to) {
                    break Some(id);
                }
            }
            Ok(Some(_)) => {}
            Ok(None) => break None,
            Err(_) => return known.and_then(|(_, id)| id),
        }
    };
    let id = newest.or_else(|| known.and_then(|(_, id)| id));
    SWITCHES.insert(file_path.to_path_buf(), (len, id.clone()));
    id
}

/// The native id a `session_switch` record moved the session to.
fn switched_to(entry: &Map<String, Value>) -> Option<String> {
    if entry.get("type").and_then(Value::as_str) != Some("session_switch") {
        return None;
    }
    entry
        .get("agentSessionId")
        .and_then(Value::as_str)
        .filter(|id| valid_id(id))
        .map(str::to_owned)
}

const CHOICES_MAX: usize = 256;
const CHOICE_OVERLAP: u64 = 4 * 1024;
const CHOICE_SCAN_BUDGET: u64 = 256 * 1024 * 1024;

static CHOICES: std::sync::LazyLock<droppen_sessions::util::BoundedMap<PathBuf, (u64, Option<droppen_sessions::CliChoice>)>> =
    std::sync::LazyLock::new(|| droppen_sessions::util::BoundedMap::new(CHOICES_MAX));

/// The model, effort and permission mode the session last ran on: its newest `config` record.
pub async fn read_cli_choice(file_path: &Path) -> Option<droppen_sessions::CliChoice> {
    let len = tokio::fs::metadata(file_path).await.ok()?.len();
    cli_choice_through(file_path, len).await
}

/// Read the newest `config` record up to byte offset `len` in `file_path`.
pub async fn cli_choice_through(file_path: &Path, len: u64) -> Option<droppen_sessions::CliChoice> {
    let known = CHOICES.get(file_path).filter(|(read, _)| *read <= len);
    if let Some((read, choice)) = &known {
        if *read == len {
            return choice.clone();
        }
    }
    let budget = known.as_ref().map_or(CHOICE_SCAN_BUDGET, |(read, _)| len - read + CHOICE_OVERLAP);
    let mut lines = droppen_sessions::util::BackwardLines::open_until(file_path, len, budget).await.ok()?;
    let mut newest = None;
    while let Ok(Some(line)) = lines.next_line().await {
        if !line.contains("\"config\"") {
            continue;
        }
        if let Some(choice) = try_parse(&line).as_ref().and_then(config_choice) {
            newest = Some(choice);
            break;
        }
    }
    let choice = newest.or_else(|| known.and_then(|(_, choice)| choice));
    CHOICES.insert(file_path.to_path_buf(), (len, choice.clone()));
    choice
}

fn config_choice(entry: &Map<String, Value>) -> Option<droppen_sessions::CliChoice> {
    if entry.get("type").and_then(Value::as_str) != Some("config") {
        return None;
    }
    let field = |key: &str| entry.get(key).and_then(Value::as_str).map(str::to_owned);
    Some(droppen_sessions::CliChoice {
        model: Nullable(field("model")),
        effort: Nullable(field("effort")),
        permission: Nullable(field("permission")),
        at: Nullable(field("timestamp")),
    })
}

/// Whether a transcript records any conversation at all.
pub async fn has_conversation(file_path: &Path) -> bool {
    let Ok(lines) = read_tail_lines(file_path, HEAD_BYTES as u64).await else {
        return false;
    };
    lines
        .iter()
        .filter_map(|line| try_parse(line))
        .any(|entry| !matches!(entry.get("type").and_then(Value::as_str), Some("session" | "session_switch")))
}

#[derive(Clone)]
struct SummaryHead {
    cwd: Option<String>,
    created_at: Option<String>,
    first_message: Option<String>,
}

/// Bounded `(mtime, size)` cache for parsed ACP transcript summary head fields.
static SUMMARY_HEAD_CACHE: LazyLock<FileCache<SummaryHead>> = LazyLock::new(|| FileCache::new(512));

/// Bounded `(mtime, size)` cache for [`read_acp_context`] (caching `None` too).
static ACP_CONTEXT_CACHE: LazyLock<FileCache<Option<ContextUsage>>> = LazyLock::new(|| FileCache::new(512));

/// Build the [`SessionSummary`] row for an ACP-format transcript file.
pub async fn summary_of_file(
    paths: &Paths,
    source: Source,
    acp_agent: Option<&str>,
    account_id: Option<String>,
    file_path: &Path,
    id: &str,
    titles: &HashMap<String, String>,
) -> Option<SessionSummary> {
    let metadata = tokio::fs::metadata(file_path).await.ok()?;
    if !metadata.is_file() {
        return None;
    }
    let mtime = mtime_ms(&metadata);
    let size = metadata.len();
    let modified = metadata.modified().map(iso8601).unwrap_or_default();
    let parsed = if let Some(cached) = SUMMARY_HEAD_CACHE.get(file_path, mtime, size) {
        cached
    } else {
        let head = read_head_lines(file_path, HEAD_BYTES).await.unwrap_or_default();
        let mut cwd = None;
        let mut created_at = None;
        let mut first_message = None;
        for entry in head.iter().filter_map(|line| try_parse(line)) {
            let field = |key: &str| entry.get(key).and_then(Value::as_str).map(str::to_owned);
            created_at = created_at.or_else(|| field("timestamp"));
            match entry.get("type").and_then(Value::as_str) {
                Some("session") => cwd = cwd.or_else(|| field("cwd")),
                Some("user") => first_message = first_message.or_else(|| field("text").filter(|text| !text.trim().is_empty())),
                _ => {}
            }
            if cwd.is_some() && first_message.is_some() {
                break;
            }
        }
        let parsed = SummaryHead {
            cwd,
            created_at,
            first_message,
        };
        SUMMARY_HEAD_CACHE.put(file_path, mtime, size, parsed.clone());
        parsed
    };
    let title = titles
        .get(id)
        .cloned()
        .or(parsed.first_message)
        .unwrap_or_else(|| "(untitled)".to_string());
    Some(SessionSummary {
        pinned: false,
        id: id.to_string(),
        source,
        scope: SessionScope::Owned,
        server: ServerId::local(paths).to_string(),
        title: title_line(&title),
        cwd: Nullable(parsed.cwd),
        repo_key: Nullable(None),
        git_branch: Nullable(None),
        updated_at: modified.clone(),
        created_at: parsed.created_at.unwrap_or(modified),
        size_bytes: size,
        file_path: file_path.to_string_lossy().into_owned(),
        status: SessionStatus::Idle,
        activity: SessionActivity::Idle,
        resident: Nullable(None),
        claude_root: None,
        acp_agent: acp_agent.map(str::to_owned),
        agent_name: None,
        account_id,
        attention_at: Nullable(None),
        unread: false,
        unread_count: 0,
        asking: false,
        children: Vec::new(),
        parent_id: Nullable(None),
    })
}

/// An ACP agent's occupancy: the newest `usage` record.
pub async fn read_acp_context(file_path: &Path) -> Option<ContextUsage> {
    let meta = tokio::fs::metadata(file_path).await.ok()?;
    let (mtime, size) = (mtime_ms(&meta), meta.len());
    if let Some(cached) = ACP_CONTEXT_CACHE.get(file_path, mtime, size) {
        return cached;
    }
    let lines = read_tail_lines(file_path, droppen_sessions::context::TAIL_BYTES).await.ok()?;
    let found = lines.iter().rev().filter_map(|line| try_parse(line)).find_map(|entry| {
        if entry.get("type").and_then(Value::as_str) != Some("usage") {
            return None;
        }
        Some(ContextUsage {
            tokens: entry.get("used").and_then(Value::as_u64)?,
            window: entry.get("size").and_then(Value::as_u64).filter(|size| *size > 0),
            model: None,
        })
    });
    ACP_CONTEXT_CACHE.put(file_path, mtime, size, found.clone());
    found
}

/// Extract a compact recent-conversation recap from an ACP transcript for
/// handing off a rotated session to a fresh native ACP session on another account.
pub async fn recent_handoff_context(file_path: &Path, max_chars: usize) -> Option<String> {
    let items = parse_transcript(file_path).await.ok()?;
    let mut turns: Vec<String> = Vec::new();
    for item in items.iter().rev() {
        let prefix = match (item.role, item.kind) {
            (Role::User, ItemKind::Text) => "User",
            (Role::Assistant, ItemKind::Text) => "Assistant",
            _ => continue,
        };
        let text = item.text.trim();
        if text.is_empty() {
            continue;
        }
        turns.push(format!("{prefix}: {text}"));
        let total: usize = turns.iter().map(|s| s.len() + 2).sum();
        if total >= max_chars || turns.len() >= 12 {
            break;
        }
    }
    if turns.is_empty() {
        return None;
    }
    turns.reverse();
    let mut joined = turns.join("\n\n");
    if joined.len() > max_chars {
        let mut cut = joined.len() - max_chars;
        while cut < joined.len() && !joined.is_char_boundary(cut) {
            cut += 1;
        }
        joined = format!("…{}", &joined[cut..]);
    }
    Some(joined)
}

/// Delete archived `.jsonl` transcripts inside `dir` whose file mtime is at or
/// before `cutoff_ms`, skipping any session id for which `skip(id)` is true,
/// and accumulating removed files into `purged`.
///
/// Unexpired files are skipped without calling `acquire_lock`. For each
/// candidate at or before `cutoff_ms`, `acquire_lock` is called once for that
/// file alone (holding the returned guard across re-check and removal) and
/// mtime, `skip`, and active-sibling presence (`dir.parent()/<filename>` via
/// `symlink_metadata`) are all re-checked under the guard before deleting.
/// Never deletes an archived transcript while an active sibling exists or if
/// probing the active path fails with any error other than
/// [`std::io::ErrorKind::NotFound`].
pub async fn purge_archived_dir<L, Fut>(dir: &Path, cutoff_ms: i64, skip: &(dyn Fn(&str) -> bool + Sync), acquire_lock: L, purged: &mut Purged)
where
    L: Fn() -> Fut,
    Fut: std::future::Future,
{
    purge_archived_dir_with(dir, cutoff_ms, skip, acquire_lock, purged, &OsPurgeFs).await;
}

trait PurgeFs: Sync {
    fn probe_active<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, std::io::Result<()>> {
        Box::pin(async move { tokio::fs::symlink_metadata(path).await.map(|_| ()) })
    }

    fn remove_file<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, std::io::Result<()>> {
        Box::pin(tokio::fs::remove_file(path))
    }
}

struct OsPurgeFs;

impl PurgeFs for OsPurgeFs {}

async fn purge_archived_dir_with<L, Fut>(
    dir: &Path,
    cutoff_ms: i64,
    skip: &(dyn Fn(&str) -> bool + Sync),
    acquire_lock: L,
    purged: &mut Purged,
    fs: &dyn PurgeFs,
) where
    L: Fn() -> Fut,
    Fut: std::future::Future,
{
    let Some(active_dir) = dir.parent() else {
        tracing::warn!(
            path = %dir.display(),
            "skipping archived ACP transcript purge because active directory could not be resolved"
        );
        return;
    };
    let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
        return;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
            continue;
        }
        let Some(id) = path.file_stem().and_then(|stem| stem.to_str()).map(str::to_owned) else {
            continue;
        };
        let pre_meta = match entry.metadata().await {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                tracing::warn!(session = %id, path = %path.display(), %error, "cannot inspect archived ACP transcript");
                continue;
            }
        };
        if !pre_meta.is_file() || mtime_ms(&pre_meta) as i64 > cutoff_ms {
            continue;
        }

        let _guard = acquire_lock().await;
        let active_path = active_dir.join(entry.file_name());
        if let Some(bytes) = purge_candidate_under_lock(&path, &active_path, &id, cutoff_ms, skip, fs).await {
            purged.add(&id, bytes);
        }
    }
}

/// Re-check one archived transcript under the caller's held lock and delete it
/// only if it is still a regular file at or before `cutoff_ms`, not skipped,
/// and has no sibling at `active_path`. Returns the deleted file size in bytes.
async fn purge_candidate_under_lock(
    archived_path: &Path,
    active_path: &Path,
    id: &str,
    cutoff_ms: i64,
    skip: &(dyn Fn(&str) -> bool + Sync),
    fs: &dyn PurgeFs,
) -> Option<u64> {
    let metadata = match tokio::fs::symlink_metadata(archived_path).await {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            tracing::warn!(session = %id, path = %archived_path.display(), %error, "cannot re-check archived ACP transcript");
            return None;
        }
    };
    if !metadata.is_file() || mtime_ms(&metadata) as i64 > cutoff_ms || skip(id) {
        return None;
    }
    match fs.probe_active(active_path).await {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Ok(()) => {
            tracing::debug!(
                session = %id,
                active = %active_path.display(),
                archived = %archived_path.display(),
                "skipping archived ACP transcript purge because an active transcript exists"
            );
            return None;
        }
        Err(error) => {
            tracing::warn!(
                session = %id,
                active = %active_path.display(),
                archived = %archived_path.display(),
                %error,
                "skipping archived ACP transcript purge because active transcript presence could not be checked"
            );
            return None;
        }
    }
    match fs.remove_file(archived_path).await {
        Ok(()) => Some(metadata.len()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            tracing::warn!(session = %id, %error, "cannot delete archived ACP transcript");
            None
        }
    }
}

#[cfg(test)]
mod latest_header_tests;
#[cfg(test)]
mod tests;
