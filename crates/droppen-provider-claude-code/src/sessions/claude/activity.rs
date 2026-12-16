//! Which Claude Code CLIs are running right now ([`live_claude_sessions`]),
//! and what a live session's transcript says it is doing
//! ([`claude_activity`]).

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;

use serde_json::Value;

use crate::claude_roots;
use crate::sessions::transcript::content_blocks;
use droppen_base::time::mtime_ms;
use droppen_instance::paths::{ClaudeRoot, Paths};
use droppen_sessions::util::{self, try_parse, FileCache};
use droppen_sessions::SessionStatus;

/// How far back [`claude_activity_status`] will look for an entry that decides
/// the session's status before giving up and calling it `Running`.
///
/// Generous, because it is only ever reached by a transcript whose whole tail is
/// tool traffic — and cheap, because reaching it at all is rare enough that the
/// budget is a backstop against a pathological file, not a normal cost.
const STATUS_SCAN_BUDGET: u64 = 8 * 1024 * 1024;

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
pub(super) const START_SLACK: std::time::Duration = std::time::Duration::from_secs(5);

/// The smallest `startedAt` read as milliseconds since the epoch: 2001-09-09.
///
/// Anything below is a registration that counts in some other unit — seconds
/// would put every CLI in 1970 — and is read as saying nothing, so liveness
/// alone decides rather than every session reading as dead.
pub(super) const MIN_STARTED_AT_MS: u64 = 1_000_000_000_000;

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
pub(super) fn known_start_ms(started_at: u64) -> u64 {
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
pub(super) fn stale(process_start: Option<std::time::SystemTime>, started_at_ms: u64) -> bool {
    let registered = known_start_ms(started_at_ms);
    match process_start {
        Some(started) if registered > 0 => started > std::time::UNIX_EPOCH + std::time::Duration::from_millis(registered) + START_SLACK,
        _ => false,
    }
}

/// Whether `cli`'s `<pid>.json` registration came from the exact live process
/// Droppen spawned for this session (matching both PID and kernel start token).
pub(super) fn is_verified_resident(cli: &LiveClaude, run: Option<&(u32, Option<String>)>) -> bool {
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
