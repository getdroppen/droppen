//! Claude Code session discovery.
//!
//! Port of the discovery half of the former TypeScript server's `claude.ts`: scan
//! `~/.claude/projects/*/<uuid>.jsonl`, derive a title/cwd/branch from the head
//! (plus the newest `custom-title` in the tail), then overlay live-process
//! status and the agent name from `~/.claude/sessions/*.json`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use futures_util::future::BoxFuture;
use serde_json::Value;

use droppen_sessions::context::ContextUsage;
use droppen_sessions::sources::{TokenUsage, UsageFile, UsageFold};
use super::transcript::{content_blocks, user_title_candidate};
use droppen_sessions::util::{self, read_head_lines, read_tail_lines, title_line, try_parse, FileCache};
use droppen_sessions::{SessionActivity, SessionScope, SessionStatus, SessionSummary, Source};
use crate::claude_roots;
use droppen_http::openapi_ext::Nullable;
use droppen_instance::paths::{ClaudeRoot, Paths};
use droppen_base::time::{iso8601, mtime_ms};

pub mod archive;
pub mod continuation;
pub mod tool_display;

const HEAD_BYTES: usize = 128 * 1024;
const TAIL_BYTES: u64 = 64 * 1024;
/// How far back [`claude_activity_status`] will look for an entry that decides
/// the session's status before giving up and calling it `Running`.
///
/// Generous, because it is only ever reached by a transcript whose whole tail is
/// tool traffic — and cheap, because reaching it at all is rare enough that the
/// budget is a backstop against a pathological file, not a normal cost.
const STATUS_SCAN_BUDGET: u64 = 8 * 1024 * 1024;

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
pub(super) async fn mark_owned(paths: &Paths, summaries: &mut [SessionSummary]) {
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
trait FinishExt {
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

/// Whether `cli`'s `<pid>.json` registration came from the exact live process
/// Droppen spawned for this session (matching both PID and kernel start token).
fn is_verified_resident(cli: &LiveClaude, run: Option<&(u32, Option<String>)>) -> bool {
    let Some((cli_pid, pid_token)) = run else {
        return false;
    };
    if !cli.filename_matches_pid || cli.pid != *cli_pid {
        return false;
    }
    match (pid_token.as_deref(), droppen_base::procs::start_token(cli.pid)) {
        (Some(recorded), Some(current)) => recorded == current,
        // Platforms without a process start token fall back to PID liveness.
        (None, None) => droppen_base::procs::alive(cli.pid),
        // Missing token on a platform that supports start tokens cannot verify identity.
        _ => false,
    }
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
static LIST_CACHE: LazyLock<FileCache<SessionSummary>> = LazyLock::new(|| FileCache::new(CACHE_MAX));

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

/// A Claude Code CLI running right now, as its registration in a root's
/// `sessions/<pid>.json` describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveClaude {
    /// The OS pid recorded in the registration file (`<pid>.json`).
    pub pid: u32,
    /// Whether the registration file's basename was `<pid>.json` matching `pid`.
    /// Required before trusting the registration as a Droppen-spawned resident's
    /// `@agentName`, while liveness checks still tolerate non-numeric filenames.
    filename_matches_pid: bool,
    /// The name other agent sessions message it by (`ListAgents`,
    /// `SendMessage`), when the registration has one.
    ///
    /// The CLI's own pick (`nameSource: "derived"`), made when it starts, so
    /// the same session can be named differently by its next process.
    pub name: Option<String>,
    /// When the CLI says it started, in ms since the epoch; 0 when it does not
    /// say, or says it in some other unit ([`MIN_STARTED_AT_MS`]). What settles
    /// two live registrations claiming one session.
    started_at_ms: u64,
}

/// How much later than its registration says a process may seem to have
/// started and still be the CLI that wrote it.
///
/// Only macOS dates a process at all ([`droppen_base::procs::start_time`]):
/// its kernel stamps the start at fork, and the CLI reads the same clock for
/// `startedAt` afterwards, so the real CLI is never later — measured at
/// 0.13–2.65 s *earlier* over 71 live CLIs, the oldest 32 days old through
/// sleep and wake. The slack absorbs only the clock being set back in between.
/// A pid handed to somebody else is dated after the registration by however
/// long its CLI ran before it died, almost always far more than this.
const START_SLACK: std::time::Duration = std::time::Duration::from_secs(5);

/// The smallest `startedAt` read as milliseconds since the epoch: 2001-09-09.
///
/// Anything below is a registration that counts in some other unit — seconds
/// would put every CLI in 1970 — and is read as saying nothing, so liveness
/// alone decides rather than every session reading as dead.
const MIN_STARTED_AT_MS: u64 = 1_000_000_000_000;

/// Every session a live Claude Code process is attached to right now, and that
/// process' registration.
///
/// Both roots are scanned: a managed session registers its pid under the managed
/// root, and a client that cannot see it would happily send into a live CLI.
/// Only these two: a stored account's own directory (`<data>/accounts/<id>/claude`)
/// is where its usage and model probes run, which are no session of anybody's;
/// the sessions run on an account live in the managed root.
pub async fn live_claude_sessions(paths: &Paths) -> HashMap<String, LiveClaude> {
    let mut out = HashMap::new();
    for root in ClaudeRoot::ALL {
        collect_live(&claude_roots::ClaudeRoots::of(paths).live_dir(root), &mut out).await;
    }
    out
}

async fn collect_live(dir: &Path, out: &mut HashMap<String, LiveClaude>) {
    let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
        return;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let file_name = entry.file_name();
        let Some(stem) = file_name.to_str().and_then(|s| s.strip_suffix(".json")) else {
            continue;
        };
        let file_pid = stem.parse::<u32>().ok();
        // Stale or unreadable registration: skip it.
        let Ok(raw) = tokio::fs::read_to_string(entry.path()).await else {
            continue;
        };
        let Some((session_id, mut cli)) = live_registration(&raw) else {
            continue;
        };
        cli.filename_matches_pid = file_pid == Some(cli.pid);
        // Two live CLIs on one session is one resuming what the other has
        // not let go of yet; the one that started last is the one answering.
        match out.get(&session_id) {
            Some(held) if held.started_at_ms > cli.started_at_ms => {}
            _ => {
                out.insert(session_id, cli);
            }
        }
    }
}

/// The session a registration names and what it says of its CLI, when that
/// CLI is still the process at its pid.
///
/// A crashed CLI leaves its file behind, so the pid has to exist. On macOS it
/// is checked once more: the process there must not have started after the
/// registration says its own did — the pid of a CLI long gone, handed to
/// somebody's build, is otherwise a live session under a name nothing answers
/// to. Linux has no start time a clock step leaves alone, and holding a
/// registration to one that moved would read a live CLI as dead (and lift the
/// block on sending into it), so there the pid's liveness is the whole rule.
fn live_registration(raw: &str) -> Option<(String, LiveClaude)> {
    let Ok(Value::Object(data)) = serde_json::from_str::<Value>(raw) else {
        return None;
    };
    let pid = u32::try_from(data.get("pid").and_then(Value::as_i64)? as i32).ok()?;
    let session_id = data.get("sessionId").and_then(Value::as_str)?;
    let started_at_ms = known_start_ms(data.get("startedAt").and_then(Value::as_u64).unwrap_or(0));
    // `exists`, not `alive`: the pid is Claude Code's own, not a child of
    // this server, so pid 1 (Claude as a container's init) counts.
    if !droppen_base::procs::exists(pid) {
        return None;
    }
    // The platform's side is unknown everywhere but macOS, and `stale` reads
    // an unknown as the same process.
    if stale(droppen_base::procs::start_time(pid), started_at_ms) {
        return None;
    }
    let name = data
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| droppen_sessions::agent_names::is_valid_agent_name(name))
        .map(str::to_owned);
    Some((
        session_id.to_string(),
        LiveClaude {
            pid,
            filename_matches_pid: true,
            name,
            started_at_ms,
        },
    ))
}

/// A registration's `startedAt` as milliseconds since the epoch, or 0 when it
/// says nothing usable: absent, or in some other unit ([`MIN_STARTED_AT_MS`]).
fn known_start_ms(started_at: u64) -> u64 {
    if started_at >= MIN_STARTED_AT_MS {
        started_at
    } else {
        0
    }
}

/// Whether the process now at a registration's pid, which started at
/// `process_start`, is somebody other than the CLI that wrote it, which says
/// it started at `started_at_ms`: it started more than [`START_SLACK`] later.
///
/// Platform-free, so every CI run holds it to its cases; the start itself is
/// only ever known on macOS ([`droppen_base::procs::start_time`]). Either side
/// unknown — no `process_start`, or a `startedAt` [`known_start_ms`] refuses —
/// is "cannot tell", which reads as the same process, as
/// `droppen_base::procs::is_same_process` reads it.
fn stale(process_start: Option<std::time::SystemTime>, started_at_ms: u64) -> bool {
    let registered = known_start_ms(started_at_ms);
    match process_start {
        Some(started) if registered > 0 => started > std::time::UNIX_EPOCH + std::time::Duration::from_millis(registered) + START_SLACK,
        _ => false,
    }
}

/// What one transcript entry says about whether the session is still working.
///
/// `None` is the important value: the entry says *nothing*, and the walk goes on
/// past it however large it was. Everything the CLI writes that is not the
/// conversation itself lands here — `queue-operation`, `attachment`,
/// `last-prompt`, `ai-title`, `system` lines, a subagent's sidechain, and a
/// `user` entry that only carries tool results.
fn decisive(entry: &serde_json::Map<String, Value>) -> Option<SessionStatus> {
    if entry.get("isSidechain") == Some(&Value::Bool(true)) {
        return None;
    }
    match entry.get("type").and_then(Value::as_str) {
        Some("assistant") => {
            let blocks = content_blocks(entry.get("message"));
            let last = blocks.last()?;
            Some(match last.get("type").and_then(Value::as_str) {
                Some("text") => SessionStatus::Waiting,
                Some("tool_use") if last.get("name").and_then(Value::as_str) == Some("AskUserQuestion") => SessionStatus::Waiting,
                _ => SessionStatus::Running,
            })
        }
        // A compact writes its summary as a `user` entry, so the plain
        // "someone spoke last" rule reads a finished compact as a turn
        // starting and pins the session to Running with nothing running.
        Some("user") if entry.get("isMeta") != Some(&Value::Bool(true)) && entry.get("isCompactSummary") != Some(&Value::Bool(true)) => {
            // A tool's result is not a person speaking. It always follows the
            // `tool_use` that asked for it, which decides the same way, so
            // skipping it changes no answer — except that these are the entries
            // that reach 1.35 MB, and stepping over them is what lets the walk
            // reach the assistant text above.
            let blocks = content_blocks(entry.get("message"));
            if !blocks.is_empty() && blocks.iter().all(|b| b.get("type").and_then(Value::as_str) == Some("tool_result")) {
                return None;
            }
            Some(SessionStatus::Running)
        }
        _ => None,
    }
}

/// The tool calls a `user` entry answers: the `tool_use_id` of each
/// `tool_result` it carries.
fn answered_calls(entry: &serde_json::Map<String, Value>) -> impl Iterator<Item = String> {
    let blocks = match entry.get("type").and_then(Value::as_str) {
        Some("user") => content_blocks(entry.get("message")),
        _ => Vec::new(),
    };
    blocks
        .into_iter()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("tool_result"))
        .filter_map(|block| block.get("tool_use_id").and_then(Value::as_str).map(str::to_owned))
}

/// Whether a deciding entry is a question the user has not answered yet: an
/// `AskUserQuestion` call as its last block, with no result for it among the
/// entries after it.
///
/// [`decisive`] reads a question as a wait whether or not it was answered,
/// because it steps over the `tool_result` that answers it; `answered` is what
/// that walk stepped over.
fn unanswered_question(entry: &serde_json::Map<String, Value>, answered: &HashSet<String>) -> bool {
    if entry.get("type").and_then(Value::as_str) != Some("assistant") {
        return false;
    }
    let blocks = content_blocks(entry.get("message"));
    let Some(last) = blocks.last() else { return false };
    last.get("type").and_then(Value::as_str) == Some("tool_use")
        && last.get("name").and_then(Value::as_str) == Some("AskUserQuestion")
        && !last.get("id").and_then(Value::as_str).is_some_and(|id| answered.contains(id))
}

/// What a live session's transcript says: [`SessionStatus`], and whether the
/// agent stopped to ask the user something.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClaudeActivity {
    /// Waiting or running, as [`claude_activity_status`] has always said.
    pub status: SessionStatus,
    /// The turn ended on an `AskUserQuestion` nobody has answered: the one wait
    /// that is genuinely on the user. A turn that ended on text is `Waiting`
    /// too, and is not this — a resident keeps every finished session's
    /// process alive, so `Waiting` alone is true of nearly all of them.
    pub asking: bool,
}

/// For a live session: waiting for user input, or still working?
///
/// [`claude_activity`]'s status alone, for the callers that ask nothing else.
pub async fn claude_activity_status(file_path: &Path) -> SessionStatus {
    claude_activity(file_path).await.status
}

/// Bounded `(mtime, size)` cache for [`claude_activity`], so idle watched or
/// live Claude sessions do not re-read up to 8 MiB of tail on every poll tick.
static ACTIVITY_CACHE: LazyLock<FileCache<ClaudeActivity>> = LazyLock::new(|| FileCache::new(512));

/// For a live session: waiting for user input, or still working — and if
/// waiting, on a question?
///
/// Walks the transcript backwards to the first entry that settles it rather than
/// over a fixed tail window. The window was 64 KiB, and the entries the CLI
/// writes around a queued message are not small: two `queue-operation` entries
/// of 30–44 KB evict everything decisive from it, at which point a session that
/// was plainly working fell through to `Waiting` and wore the "input?" badge.
/// Measured at 37 minutes of that in one real session — one stretch of 24 —
/// triggered precisely by the user queueing messages.
///
/// The cost is unchanged for the common case: the first read is the same 64 KiB
/// as before and holds the deciding entry in every ordinary session, so the
/// five-second poll over every live claude session pays exactly what it did.
/// Only a transcript whose tail is genuinely all indecisive pays for more, in
/// doubling chunks, and [`STATUS_SCAN_BUDGET`] is where that stops.
pub async fn claude_activity(file_path: &Path) -> ClaudeActivity {
    let settled = |status| ClaudeActivity { status, asking: false };
    let stamp = tokio::fs::metadata(file_path)
        .await
        .ok()
        .map(|meta| (mtime_ms(&meta), meta.len()));
    if let Some((mtime, size)) = stamp {
        if let Some(cached) = ACTIVITY_CACHE.get(file_path, mtime, size) {
            return cached;
        }
    }
    let Ok(mut scan) = util::BackwardLines::open(file_path, STATUS_SCAN_BUDGET).await else {
        return settled(SessionStatus::Running);
    };
    // The results the walk has stepped over: what tells an answered question
    // from an open one once the walk reaches it.
    let mut answered = HashSet::new();
    let result = loop {
        match scan.next_line().await {
            Ok(Some(line)) => {
                let Some(entry) = try_parse(&line) else { continue };
                if let Some(status) = decisive(&entry) {
                    let asking = status == SessionStatus::Waiting && unanswered_question(&entry, &answered);
                    break ClaudeActivity { status, asking };
                }
                answered.extend(answered_calls(&entry));
            }
            // Megabytes of transcript with nothing decisive in them is heavy
            // tool traffic, not an idle session: claiming it wants input is the
            // one direction that actually costs the user something.
            Ok(None) if scan.capped() => {
                tracing::debug!(path = %file_path.display(), "no decisive transcript entry within the status scan budget");
                break settled(SessionStatus::Running);
            }
            // The whole file, and nobody has spoken: nothing is running.
            Ok(None) => break settled(SessionStatus::Waiting),
            Err(_) => return settled(SessionStatus::Running),
        }
    };
    if let Some((mtime, size)) = stamp {
        ACTIVITY_CACHE.put(file_path, mtime, size, result);
    }
    result
}

/// Ids the user archived out of the list.
pub async fn archived_ids(paths: &Paths) -> HashSet<String> {
    archive::archived_ids(paths)
}

/// Every `<uuid>.jsonl` under one root's projects directory.
async fn root_transcripts(paths: &Paths, root: ClaudeRoot) -> Vec<(PathBuf, String)> {
    let Ok(mut project_dirs) = tokio::fs::read_dir(claude_roots::ClaudeRoots::of(paths).projects_dir(root)).await else {
        return vec![];
    };
    let mut files = Vec::new();
    while let Ok(Some(project)) = project_dirs.next_entry().await {
        let Ok(mut entries) = tokio::fs::read_dir(project.path()).await else {
            continue;
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(id) = name.strip_suffix(".jsonl") else { continue };
            files.push((entry.path(), id.to_string()));
        }
    }
    files
}

/// Lightweight count of non-archived Claude sessions across both roots,
/// without reading transcripts or probing live CLI processes.
pub async fn count_claude_sessions(paths: &Paths) -> usize {
    let archived = archived_ids(paths).await;
    let mut ids: HashSet<String> = HashSet::new();
    for root in ClaudeRoot::ALL {
        for (_path, id) in root_transcripts(paths, root).await {
            if !archived.contains(&id) {
                ids.insert(id);
            }
        }
    }
    ids.len()
}

/// Every non-archived Claude session in either root, with live-process status
/// and account bindings applied.
///
/// `bindings` is the `sessionAccounts` map from the account store; it is passed
/// in rather than read here so session discovery keeps no dependency on the
/// account subsystem's caching.
pub async fn list_claude_sessions(paths: &Paths, bindings: &BTreeMap<String, String>) -> Vec<SessionSummary> {
    list_claude_sessions_filtered(paths, bindings, false).await
}

/// Every archived Claude session still present on disk in either root.
pub async fn list_archived_claude_sessions(paths: &Paths, bindings: &BTreeMap<String, String>) -> Vec<SessionSummary> {
    list_claude_sessions_filtered(paths, bindings, true).await
}

async fn list_claude_sessions_filtered(
    paths: &Paths,
    bindings: &BTreeMap<String, String>,
    only_archived: bool,
) -> Vec<SessionSummary> {
    // [`summarize_file`] takes a path and no instance, because a transcript is a
    // file on this machine and belongs to nobody here. This is where the index
    // it writes into is named — on the way past, by the caller that does hold a
    // `Paths`. See [`droppen_sessions::index::current`].
    droppen_sessions::index::install(paths);
    let archived = archived_ids(paths).await;

    // Ids are uuids, so a collision across roots means one file was copied by
    // hand. The managed copy wins: it is the one remote-hand knows how to spawn.
    let mut by_id: HashMap<String, SessionSummary> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    for root in ClaudeRoot::ALL {
        for (path, id) in root_transcripts(paths, root).await {
            if archived.contains(&id) != only_archived {
                continue;
            }
            let Ok(summary) = summarize_file(&path, &id, root).await else { continue };
            if let Some(previous) = by_id.get(&id) {
                warn_duplicate(&id, &previous.file_path, &summary.file_path);
            } else {
                order.push(id.clone());
            }
            by_id.insert(id, summary);
        }
    }

    let mut summaries: Vec<SessionSummary> = order.into_iter().filter_map(|id| by_id.remove(&id)).collect();
    for summary in &mut summaries {
        summary.account_id = bindings.get(&summary.id).cloned();
    }
    summaries.finish(paths).await;
    summaries
}

/// Ids already reported as living in both roots, so the warning stays a one-off.
static WARNED_DUPLICATES: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

fn warn_duplicate(id: &str, previous: &str, winner: &str) {
    // The global feed re-lists every few seconds; one line per id is plenty.
    if WARNED_DUPLICATES.lock().expect("duplicate warnings poisoned").insert(id.to_string()) {
        tracing::warn!(%id, %winner, %previous, "claude session exists in both roots; using the managed copy");
    }
}

/// A located transcript and the config root it belongs to.
#[derive(Debug, Clone)]
pub struct ClaudeSessionFile {
    /// Absolute path of the transcript.
    pub file_path: PathBuf,
    /// Which root it was found in.
    pub root: ClaudeRoot,
}

/// Locate a session's transcript by id, managed root first.
///
/// Anything that is not a plain file name is rejected outright, so an id can
/// never walk out of the projects directory. Managed wins ties for the same
/// reason it wins in the list: it is the copy remote-hand knows how to spawn.
pub async fn find_claude_session(paths: &Paths, id: &str) -> Option<ClaudeSessionFile> {
    if archived_ids(paths).await.contains(id) {
        return None;
    }
    for root in [ClaudeRoot::Managed, ClaudeRoot::Local] {
        if let Some(file_path) = find_in_root(paths, root, id).await {
            return Some(ClaudeSessionFile { file_path, root });
        }
    }
    None
}

/// Whether an id can name a transcript file at all.
///
/// Anything that is not a plain file name is rejected outright, so an id can
/// never walk out of a projects directory. Dots are tolerated *inside* a name —
/// the CLIs have never minted one, but a lookup that refused would 404 a session
/// the user can see — while a name made only of dots is refused, because
/// `<project>/<id>` for `id = ".."` is the projects directory itself. That is
/// not a hypothetical: everything that strips `.jsonl` off a located path and
/// treats the remainder as this session's own directory would then be handed a
/// directory holding every session there is.
///
/// An id that becomes a *directory* of its own is held to the stricter
/// [`droppen_sessions::reference::is_path_segment_id`] instead.
pub fn is_session_id(id: &str) -> bool {
    !id.is_empty() && !id.bytes().all(|b| b == b'.') && id.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '.' || c == '-')
}

/// Three-state probe of one *named* Claude root for session `id`'s transcript
/// file (`<projects>/<project>/<id>.jsonl`).
///
/// Unlike [`find_in_root`], distinguishes a confirmed absence
/// ([`droppen_sessions::DiskPresence::Missing`]) from a filesystem read error
/// ([`droppen_sessions::DiskPresence::Error`]) so boot-time orphan pruning
/// never deletes metadata or ownership entries when a root is unreadable.
///
/// The archive list is deliberately not consulted: discovery layers the hiding
/// rule on top, while orphan pruning checks raw file presence.
pub async fn probe_in_root(paths: &Paths, root: ClaudeRoot, id: &str) -> droppen_sessions::DiskPresence {
    if !is_session_id(id) {
        return droppen_sessions::DiskPresence::Missing;
    }
    let projects_dir = claude_roots::ClaudeRoots::of(paths).projects_dir(root);
    let mut project_dirs = match tokio::fs::read_dir(&projects_dir).await {
        Ok(dirs) => dirs,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return droppen_sessions::DiskPresence::Missing;
        }
        Err(error) => {
            tracing::warn!(
                path = %projects_dir.display(),
                session = %id,
                %error,
                "failed to read Claude projects directory; treating transcript as present"
            );
            return droppen_sessions::DiskPresence::Error;
        }
    };
    let mut had_error = false;
    loop {
        match project_dirs.next_entry().await {
            Ok(Some(project)) => {
                let candidate = project.path().join(format!("{id}.jsonl"));
                match tokio::fs::metadata(&candidate).await {
                    Ok(_) => return droppen_sessions::DiskPresence::Present,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::NotFound
                            || error.kind() == std::io::ErrorKind::NotADirectory =>
                    {
                        // A stray regular file inside `projects/` (e.g. `.DS_Store`)
                        // produces `ENOTDIR` when stating `<file>/<id>.jsonl`; that is
                        // not a root read error.
                    }
                    Err(error) => {
                        tracing::warn!(
                            path = %candidate.display(),
                            session = %id,
                            %error,
                            "failed to stat Claude transcript candidate; treating transcript as present"
                        );
                        had_error = true;
                    }
                }
            }
            Ok(None) => break,
            Err(error) => {
                tracing::warn!(
                    path = %projects_dir.display(),
                    session = %id,
                    %error,
                    "failed while iterating Claude projects directory; treating transcript as present"
                );
                had_error = true;
                break;
            }
        }
    }
    if had_error {
        droppen_sessions::DiskPresence::Error
    } else {
        droppen_sessions::DiskPresence::Missing
    }
}

/// Three-state probe across both Managed and Local Claude roots.
async fn claude_disk_presence(paths: &Paths, id: &str) -> droppen_sessions::DiskPresence {
    let managed = probe_in_root(paths, ClaudeRoot::Managed, id).await;
    if managed == droppen_sessions::DiskPresence::Present {
        return droppen_sessions::DiskPresence::Present;
    }
    managed.or(probe_in_root(paths, ClaudeRoot::Local, id).await)
}

/// A session's transcript in one *named* root, ignoring the other.
///
/// The archive list is deliberately not consulted: this answers "is the file
/// there", which is what discovery and continuation need. Discovery layers the
/// hiding rule on top; boot pruning uses [`probe_in_root`] so filesystem errors
/// are never treated as confirmed absence.
pub async fn find_in_root(paths: &Paths, root: ClaudeRoot, id: &str) -> Option<PathBuf> {
    if !is_session_id(id) {
        return None;
    }
    let mut project_dirs = tokio::fs::read_dir(claude_roots::ClaudeRoots::of(paths).projects_dir(root)).await.ok()?;
    while let Ok(Some(project)) = project_dirs.next_entry().await {
        let candidate = project.path().join(format!("{id}.jsonl"));
        if tokio::fs::metadata(&candidate).await.is_ok() {
            return Some(candidate);
        }
    }
    None
}

/// Just the path of [`find_claude_session`].
pub async fn find_claude_session_file(paths: &Paths, id: &str) -> Option<PathBuf> {
    Some(find_claude_session(paths, id).await?.file_path)
}

/// Locate a Claude Code session's `.jsonl` transcript file on disk even if the
/// session is archived. Used by resident drivers when inspecting stale archived
/// transcripts or corroborating background work.
pub(crate) async fn find_claude_session_file_including_archived(paths: &Paths, id: &str) -> Option<PathBuf> {
    for root in [ClaudeRoot::Managed, ClaudeRoot::Local] {
        if let Some(file_path) = find_in_root(paths, root, id).await {
            return Some(file_path);
        }
    }
    None
}

/// One session's row, with live status applied, or `None` when it is gone.
pub async fn load_claude_summary(paths: &Paths, id: &str) -> Option<SessionSummary> {
    droppen_sessions::index::install(paths);
    let found = find_claude_session(paths, id).await?;
    let mut summary = summarize_file(&found.file_path, id, found.root).await.ok()?;
    std::slice::from_mut(&mut summary).finish(paths).await;
    Some(summary)
}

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
