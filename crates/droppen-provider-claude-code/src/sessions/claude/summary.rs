//! One transcript as a list row ([`summarize_file`]), the two cache tiers
//! that spare a listing from reading it again, and the overlays a listing
//! and a single-row lookup both apply ([`FinishExt`]).

use std::collections::HashMap;
use std::path::Path;
use std::sync::LazyLock;

use serde_json::Value;

use super::activity::{claude_activity, is_verified_resident, live_claude_sessions};
use crate::sessions::transcript::user_title_candidate;
use droppen_base::time::{iso8601, mtime_ms};
use droppen_http::openapi_ext::Nullable;
use droppen_instance::paths::{ClaudeRoot, Paths};
use droppen_sessions::util::{read_head_lines, read_tail_lines, title_line, try_parse, FileCache};
use droppen_sessions::{SessionActivity, SessionScope, SessionStatus, SessionSummary, Source};

const HEAD_BYTES: usize = 128 * 1024;
pub(super) const TAIL_BYTES: u64 = 64 * 1024;

/// Whose a claude session is, as far as the root it lives in can say.
///
/// The managed root belongs to this instance and nothing else can be in it, so a
/// transcript's directory settles the common case with no bookkeeping. It cannot
/// settle the other one: a session started on the *local login* is deliberately
/// written to the user's own `~/.claude`, and is still this server's. Those are
/// promoted afterwards, from the registry, by [`mark_owned`].
pub fn scope_of(root: ClaudeRoot) -> SessionScope {
    match root {
        ClaudeRoot::Managed => SessionScope::Owned,
        ClaudeRoot::Local => SessionScope::External,
    }
}

/// Promote the rows this instance's own registry claims, and name the server.
///
/// One read of the registry per listing rather than one per row. It runs after
/// [`summarize_file`] rather than inside it because that answer is cached
/// against the transcript's mtime, and ownership can change — a local session
/// recorded as ours, or its row pruned at boot — without the file moving at all.
/// `server` is filled in here for the same reason: a rename moves it, and the
/// transcript does not.
///
/// Every row gets a server, including the ones this instance does not own —
/// see [`SessionSummary::server`], which says why the two are different claims.
/// So there is no early return on an empty registry any more: the rows still
/// have to be told which server is answering for them.
pub(in super::super) async fn mark_owned(paths: &Paths, summaries: &mut [SessionSummary]) {
    let local = droppen_instance::identity::ServerId::local(paths);
    let owned = droppen_sessions::owned_sessions::read(paths).await;
    for summary in summaries {
        match owned.server_of(Source::Claude, &summary.id) {
            Some(server) => {
                summary.server = server.to_string();
                summary.scope = SessionScope::Owned;
            }
            // Either a transcript in this instance's managed root — owned by the
            // directory it sits in, with no registry row to read — or somebody
            // else's session this server merely found. Both are reached through
            // this server, and that is what the field says.
            None => summary.server = local.to_string(),
        }
    }
}

/// The overlays a listing and a single-row lookup both apply to Claude rows.
pub(super) trait FinishExt {
    /// Apply live status and agent name, the user's own title and ownership.
    ///
    /// None of them is in the cached row, because each can change without the
    /// transcript moving at all — which is why the list and the detail view must
    /// both run this, or a detail that disagreed with the row the user clicked
    /// would read as a different session.
    async fn finish(&mut self, paths: &Paths);
}

impl FinishExt for [SessionSummary] {
    async fn finish(&mut self, paths: &Paths) {
        if self.is_empty() {
            return;
        }
        let live = live_claude_sessions(paths).await;
        let titles = droppen_sessions::custom_titles(paths, Source::Claude).await;
        mark_owned(paths, self).await;
        let verified_runs = verified_claude_runs(paths);
        for summary in self.iter_mut() {
            let cli = live.get(&summary.id);
            if cli.is_some() {
                let activity = claude_activity(Path::new(&summary.file_path)).await;
                (summary.status, summary.asking) = (activity.status, activity.asking);
            }
            // Set on every row, live or not, so a name never outlives the
            // registration it was read from. For owned sessions, only trust a
            // `<pid>.json` registration whose pid and start token match a live
            // Droppen-spawned resident in `runs` — blocking shell-capable
            // sessions from spoofing or squatting another session's `@name`.
            let trusted_name = match summary.scope {
                SessionScope::Owned => cli
                    .filter(|cli| is_verified_resident(cli, verified_runs.get(&summary.id)))
                    .and_then(|cli| cli.name.clone()),
                SessionScope::External => cli.and_then(|cli| cli.name.clone()),
            };
            summary.agent_name = trusted_name.clone();
            if summary.scope == SessionScope::Owned {
                if let Some(name) = trusted_name.as_deref() {
                    droppen_sessions::agent_names::observe(paths, Source::Claude, &summary.id, name);
                }
            }
            if let Some(custom) = titles.get(&summary.id) {
                summary.title = custom.clone();
            }
        }
    }
}

/// Live Claude resident `(cli_pid, pid_token)` entries recorded by Droppen in
/// this instance's `runs` journal, keyed by `session_id` (newest row wins).
fn verified_claude_runs(paths: &Paths) -> HashMap<String, (u32, Option<String>)> {
    let db = droppen_instance::db::at(paths.instance_db());
    db.read(|conn| {
        let mut stmt = conn.prepare_cached("SELECT payload FROM runs ORDER BY ordinal")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut out = HashMap::new();
        for json in rows.flatten() {
            if !json.contains("\"claude\"") {
                continue;
            }
            let Ok(value) = serde_json::from_str::<Value>(&json) else {
                continue;
            };
            if value.get("source").and_then(Value::as_str) != Some(Source::Claude.as_str()) {
                continue;
            }
            let Some(session_id) = value.get("session_id").and_then(Value::as_str) else {
                continue;
            };
            let Some(cli_pid) = value
                .get("cli_pid")
                .and_then(Value::as_u64)
                .and_then(|pid| u32::try_from(pid).ok())
                .filter(|&pid| pid > 0)
            else {
                continue;
            };
            let pid_token = value.get("pid_token").and_then(Value::as_str).map(str::to_owned);
            out.insert(session_id.to_string(), (cli_pid, pid_token));
        }
        Ok(out)
    })
    .unwrap_or_default()
}

/// How many transcripts the in-memory tier holds before it is emptied.
///
/// There was no bound at all, and that was a leak rather than a simplification:
/// nothing ever dropped the entry for a transcript that had since been archived,
/// deleted or renamed, so a server that lists every few seconds for a fortnight
/// accumulated a summary for every session it had ever seen. The cap is far
/// above the corpus — 70 transcripts on the machine this was measured on — so
/// the working set never reaches it.
///
/// Emptied wholesale rather than evicted one at a time, following [`droppen_sessions::repo`]
/// which made the same trade for the same reason: an LRU needs a second
/// structure to maintain, and being wrong costs a re-read. It costs less than it
/// used to, at that — a cleared entry is now found again in the durable index by
/// a `stat`, not by re-parsing 192 KiB of transcript.
const CACHE_MAX: usize = 2048;

/// Summaries keyed by transcript path, invalidated by mtime and size — the same
/// module-level cache the TypeScript keeps, so a list refresh only re-reads the
/// files that actually changed.
///
/// The near tier of two. This one is a `HashMap` lookup and dies with the
/// process; behind it sits [`droppen_sessions::index`], which is what stops a restart
/// costing 11.2 MB of head and tail parsing before the first list appears.
pub(super) static LIST_CACHE: LazyLock<FileCache<SessionSummary>> = LazyLock::new(|| FileCache::new(CACHE_MAX));

/// A summary as `index.db` stored it, read with tolerance for the fields added
/// since.
///
/// A row is stored *before* the overlays run, so every field an overlay fills
/// in is at its default in the payload anyway — which is what makes defaulting
/// one that a previous build never wrote correct rather than merely convenient.
/// `unreadCount` is the one such field that is required on the wire; without
/// this, every summary cached before it existed would fail to parse and the
/// first list after an upgrade would re-read every transcript's head and tail.
fn from_index(mut payload: serde_json::Value) -> Option<SessionSummary> {
    if let Some(row) = payload.as_object_mut() {
        row.entry("unreadCount").or_insert(serde_json::Value::from(0));
    }
    serde_json::from_value(payload).ok()
}

/// Read one transcript's head (and `custom-title` tail) into a list row.
pub async fn summarize_file(file_path: &Path, id: &str, root: ClaudeRoot) -> std::io::Result<SessionSummary> {
    let metadata = tokio::fs::metadata(file_path).await?;
    let mtime = mtime_ms(&metadata);
    let mark = droppen_sessions::index::Watermark::of(file_path, &metadata);
    // Size as well as mtime, so the near tier agrees with the durable one
    // about what "unchanged" means.
    if let Some(summary) = LIST_CACHE.get(file_path, mtime, metadata.len()) {
        return Ok(summary);
    }

    // What some previous boot worked out about this exact file. The watermark is
    // the entire check: same path, same length, same mtime, or it is a miss and
    // the transcript gets read like there was no index at all.
    let index = droppen_sessions::index::current();
    if let Some(summary) = index
        .as_ref()
        .and_then(|index| index.summary::<serde_json::Value>(Source::Claude, id, mark))
        .and_then(from_index)
        // The root is an input to the answer — it decides `scope` — and it is
        // the one input that is not the file, so the watermark cannot vouch for
        // it. A row that was written under the other root is refused rather than
        // trusted: an external session that came back from a restart marked
        // owned would be offered a send button it must not have.
        .filter(|summary: &SessionSummary| summary.claude_root == Some(root))
    {
        LIST_CACHE.put(file_path, mtime, summary.size_bytes, summary.clone());
        return Ok(summary);
    }

    let lines = read_head_lines(file_path, HEAD_BYTES).await?;
    let mut cwd: Option<String> = None;
    let mut git_branch: Option<String> = None;
    let mut title: Option<String> = None;
    let mut summary_title: Option<String> = None;
    let mut fallback_title: Option<String> = None;
    let mut custom_title: Option<String> = None;
    let mut created_at: Option<String> = None;

    for line in &lines {
        let Some(entry) = try_parse(line) else { continue };
        // The session's own idea of when it began, which survives copying the
        // file around in a way the filesystem's birth time does not.
        if created_at.is_none() {
            created_at = entry
                .get("timestamp")
                .and_then(Value::as_str)
                .filter(|stamp| !stamp.is_empty())
                .map(str::to_owned);
        }
        if cwd.is_none() {
            cwd = entry.get("cwd").and_then(Value::as_str).map(str::to_owned);
        }
        if git_branch.is_none() {
            git_branch = entry
                .get("gitBranch")
                .and_then(Value::as_str)
                .filter(|b| !b.is_empty())
                .map(str::to_owned);
        }
        let entry_type = entry.get("type").and_then(Value::as_str);
        if entry_type == Some("custom-title") {
            if let Some(value) = entry.get("customTitle").and_then(Value::as_str).filter(|t| !t.trim().is_empty()) {
                custom_title = Some(value.to_string());
            }
        }
        if summary_title.is_none() && entry_type == Some("summary") {
            summary_title = entry.get("summary").and_then(Value::as_str).map(str::to_owned);
        }
        if title.is_none() {
            title = user_title_candidate(&entry);
        }
        if fallback_title.is_none() && entry_type == Some("queue-operation") {
            fallback_title = entry
                .get("content")
                .and_then(Value::as_str)
                .filter(|c| !c.trim().is_empty())
                .map(str::to_owned);
        }
    }

    // Claude Code appends its generated/edited session name near the end of the
    // file; the newest custom-title line wins over anything found in the head.
    // An unreadable tail leaves the head-derived titles in place.
    if let Ok(tail) = read_tail_lines(file_path, TAIL_BYTES).await {
        for line in tail.iter().rev() {
            if !line.contains("\"custom-title\"") {
                continue;
            }
            let Some(entry) = try_parse(line) else { continue };
            if entry.get("type").and_then(Value::as_str) != Some("custom-title") {
                continue;
            }
            if let Some(value) = entry.get("customTitle").and_then(Value::as_str).filter(|t| !t.trim().is_empty()) {
                custom_title = Some(value.to_string());
                break;
            }
        }
    }

    let picked = custom_title.or(summary_title).or(title).or(fallback_title);
    let summary = SessionSummary {
        pinned: false,
        id: id.to_string(),
        source: Source::Claude,
        scope: scope_of(root),
        // Both overlays, applied by `mark_owned` on the copy that goes out: the
        // row cached here is keyed on the transcript, and neither whose the
        // session is nor what this server is called is written in the file.
        server: String::new(),
        title: picked.as_deref().map(title_line).unwrap_or_else(|| "(untitled)".to_string()),
        cwd: Nullable(cwd),
        // Filled in by `droppen_sessions::repo::apply`, which spawns one `git`
        // per distinct directory rather than one per row.
        repo_key: Nullable(None),
        git_branch: Nullable(git_branch),
        updated_at: metadata.modified().map(iso8601).unwrap_or_default(),
        // An undated transcript falls back to the file's own birth time, and to
        // its mtime on a filesystem that does not keep one.
        created_at: created_at.unwrap_or_else(|| metadata.created().or_else(|_| metadata.modified()).map(iso8601).unwrap_or_default()),
        size_bytes: metadata.len(),
        file_path: file_path.to_string_lossy().into_owned(),
        status: SessionStatus::Idle,
        // Both refined by `droppen_sessions::DriverStates::apply` for the
        // sessions this server drives; a row nobody drives keeps these.
        activity: SessionActivity::Idle,
        resident: Nullable(None),
        claude_root: Some(root),
        acp_agent: None,
        // The live CLI's, applied by the callers below with `status`: a name
        // lasts as long as the process that picked it, not the transcript.
        agent_name: None,
        account_id: None,
        // Filled in by `droppen_sessions::attention::apply`, which memoises the transcript
        // read this cache would otherwise repeat for it.
        attention_at: Nullable(None),
        unread: false,
        unread_count: 0,
        // Live status, applied by the callers below with `status`.
        asking: false,
        children: Vec::new(),
        parent_id: Nullable(None),
    };
    LIST_CACHE.put(file_path, mtime, summary.size_bytes, summary.clone());
    // Both tiers hold the row *before* the overlays — ownership, live status,
    // the user's own title, the account binding. Those are applied to the copy
    // that goes out, by the callers below, because each of them can change
    // without the transcript being touched at all.
    if let Some(index) = index {
        index.remember_summary(Source::Claude, id, mark, &summary);
    }
    Ok(summary)
}
