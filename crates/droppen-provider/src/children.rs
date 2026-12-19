//! OS-level fallback detecting non-MCP descendant processes under a resident
//! agent's PID.
//!
//! Claude Code, Codex, and ACP agents spawn stdio MCP servers (such as
//! Droppen's own `droppen-server mcp-agents` and user-configured MCP servers)
//! that stay alive for the lifetime of the agent process. Those are expected
//! idle children and must NOT block retirement. Any other live child or
//! process-group member (for example a background shell, `Monitor` script,
//! `sleep`, or test runner) indicates real background work and keeps the
//! resident alive until it exits.
//!
//! Fails closed: if `cli_pid <= 1` or the process table cannot be read (for
//! example `ps` and `/proc` fail or time out), this module returns `Err(())` so
//! callers treat the resident as having active non-MCP children rather than
//! killing hidden background work.

mod mcp_specs;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use droppen_base::procs::ProcessInfo;
use futures_util::future::BoxFuture;
use serde_json::Value;

pub use mcp_specs::{
    collect_codex_toml_mcp_specs, collect_mcp_specs_from_codex_toml, collect_mcp_specs_from_codex_toml_str, collect_mcp_specs_from_json,
    is_mcp_process, McpSpec,
};

/// How long a successful process-table snapshot is shared across concurrent
/// residents (avoiding a `ps` fork storm at boot or simultaneous idle checks).
const SNAPSHOT_TTL: Duration = Duration::from_secs(2);

/// How long a failed probe is cached so a broken `ps` is neither hammered by
/// every resident in a boot wave nor stuck stale for long.
const ERROR_SNAPSHOT_TTL: Duration = Duration::from_millis(500);

/// Minimum interval between repeated "failed to read process table" warnings so
/// a host without readable process info does not spam logs on every probe.
const ERROR_WARN_INTERVAL: Duration = Duration::from_secs(60);

/// Pluggable process-table snapshot provider (defaults to
/// [`droppen_base::procs::list_processes`]; overridable in tests).
pub type ProcessLister = Arc<dyn Fn() -> BoxFuture<'static, Option<Vec<ProcessInfo>>> + Send + Sync>;

struct CachedSnapshot {
    at: Instant,
    processes: Option<Vec<ProcessInfo>>,
}

struct CachedSpecs {
    stamp: Option<(SystemTime, u64)>,
    specs: Vec<McpSpec>,
}

/// Injectable OS process-start-token reader (`droppen_base::procs::start_token`
/// in production; overridable in tests to simulate PID reuse and unreadable
/// start times).
pub type StartTokenReader = Arc<dyn Fn(u32) -> Option<String> + Send + Sync>;

/// Shared, concurrency-bounded process snapshot and MCP-config cache.
///
/// Serializes process-table snapshots through a `tokio::sync::Mutex` with a
/// short TTL so dozens of residents waking up simultaneously share a single
/// snapshot, and caches parsed JSON MCP config files by `(mtime, len)` off the
/// async runtime via `spawn_blocking`.
pub struct ProcessTableCache {
    lister: ProcessLister,
    start_tokens: StartTokenReader,
    snapshot: tokio::sync::Mutex<Option<CachedSnapshot>>,
    last_error_warn: Mutex<Option<Instant>>,
    spec_cache: Arc<Mutex<HashMap<PathBuf, CachedSpecs>>>,
}

impl Default for ProcessTableCache {
    fn default() -> Self {
        Self::with_lister(Arc::new(|| Box::pin(droppen_base::procs::list_processes())))
    }
}

impl ProcessTableCache {
    /// Construct a cache backed by `lister` (used by tests to inject failing or
    /// synthetic process tables without spawning `/bin/ps`).
    pub fn with_lister(lister: ProcessLister) -> Self {
        Self::with_lister_and_tokens(lister, Arc::new(droppen_base::procs::start_token))
    }

    /// Construct a cache with both a custom process lister and a custom start
    /// token reader (used by tests to verify triple-check PID-reuse guards).
    pub fn with_lister_and_tokens(lister: ProcessLister, start_tokens: StartTokenReader) -> Self {
        Self {
            lister,
            start_tokens,
            snapshot: tokio::sync::Mutex::new(None),
            last_error_warn: Mutex::new(None),
            spec_cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Read the immutable kernel start token for `pid`.
    pub fn start_token(&self, pid: u32) -> Option<String> {
        (self.start_tokens)(pid)
    }

    /// Return a recent process table snapshot, running at most one probe per
    /// TTL across all callers.
    pub async fn snapshot(&self) -> Option<Vec<ProcessInfo>> {
        self.snapshot_inner(false, None).await
    }

    /// Return a process table snapshot taken no earlier than `min_at` (and
    /// within `SNAPSHOT_TTL`), so post-turn idle checks never reuse a stale
    /// pre-turn snapshot that predates a child spawned during the turn.
    pub async fn snapshot_since(&self, min_at: Instant) -> Option<Vec<ProcessInfo>> {
        self.snapshot_inner(false, Some(min_at)).await
    }

    /// Return a fresh process table snapshot, bypassing `SNAPSHOT_TTL` so
    /// post-exit archive cleanup sees the true live OS state immediately.
    pub async fn fresh_snapshot(&self) -> Option<Vec<ProcessInfo>> {
        self.snapshot_inner(true, None).await
    }

    /// Run one serialized process-table probe without overwriting the shared
    /// TTL cache (used for one-shot pre-first-turn startup snapshots so they
    /// never serve stale pre-turn data to subsequent post-turn idle probes).
    pub async fn uncached_snapshot(&self) -> Option<Vec<ProcessInfo>> {
        let _guard = self.snapshot.lock().await;
        (self.lister)().await
    }

    async fn snapshot_inner(&self, force_fresh: bool, min_at: Option<Instant>) -> Option<Vec<ProcessInfo>> {
        let mut guard = self.snapshot.lock().await;
        if !force_fresh {
            if let Some(cached) = guard.as_ref() {
                let ttl = if cached.processes.is_some() {
                    SNAPSHOT_TTL
                } else {
                    ERROR_SNAPSHOT_TTL
                };
                let fresh_enough = min_at.is_none_or(|since| cached.at >= since);
                if fresh_enough && cached.at.elapsed() < ttl {
                    return cached.processes.clone();
                }
            }
        }
        let fresh = (self.lister)().await;
        if fresh.is_none() {
            let mut last = self.last_error_warn.lock().expect("last_error_warn poisoned");
            if last.is_none_or(|at| at.elapsed() >= ERROR_WARN_INTERVAL) {
                *last = Some(Instant::now());
                tracing::warn!(
                    "failed to read process table; treating resident as having active non-MCP children (rate-limited to 1/min)"
                );
            }
        }
        *guard = Some(CachedSnapshot {
            at: Instant::now(),
            processes: fresh.clone(),
        });
        fresh
    }

    /// Load configured stdio MCP specs from JSON files without blocking the
    /// async runtime, reusing cached parses whenever `(mtime, len)` matches.
    pub async fn load_json_mcp_specs(&self, files: Vec<PathBuf>) -> Vec<McpSpec> {
        if files.is_empty() {
            return Vec::new();
        }
        let cache = self.spec_cache.clone();
        tokio::task::spawn_blocking(move || load_json_mcp_specs_cached(&cache, &files))
            .await
            .unwrap_or_default()
    }
}

/// One live non-MCP child process captured during descendant probing.
///
/// The raw `command` and `start_token` are kept ONLY in memory for triple
/// `(pgid, start_token, command)` verification before signalling on archive
/// retirement; logs, audit records, and API responses must use
/// [`ChildProcess::safe_label`] (`pid + basename`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildProcess {
    /// OS process id.
    pub pid: u32,
    /// Parent OS process id observed at snapshot time.
    pub ppid: u32,
    /// Process group id observed at snapshot time.
    pub pgid: u32,
    /// Immutable OS process start token (`droppen_base::procs::start_token`)
    /// observed at snapshot time.
    pub start_token: Option<String>,
    /// Full command line observed at snapshot time (never logged or returned).
    pub command: String,
}

impl ChildProcess {
    /// Safe display label containing ONLY `pid` and executable basename
    /// (never command-line arguments, preventing credential leaks in logs,
    /// API responses, and `agent_audit_log`).
    pub fn safe_label(&self) -> String {
        child_label(self.pid, &self.command)
    }
}

/// Format a child process as `"pid <pid>: <basename>"` with ZERO arguments.
pub fn child_label(pid: u32, command: &str) -> String {
    let argv0 = command.split_whitespace().next().unwrap_or("");
    let raw_name = basename(argv0).trim_start_matches('-').trim();
    let name = if raw_name.is_empty() { "unknown" } else { raw_name };
    let clipped: String = name.chars().take(64).collect();
    format!("pid {pid}: {clipped}")
}

/// Result of verifying and terminating recorded non-MCP child processes after
/// a resident process exits on archive.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChildTerminationOutcome {
    /// Safe `"pid N: <basename>"` labels confirmed no longer running.
    pub terminated: Vec<String>,
    /// Safe `"pid N: <basename>"` labels still running (or unverified).
    pub surviving: Vec<String>,
}

/// How long archive cleanup waits after sending `SIGTERM` to verified
/// same-process-group children before reporting stubborn ones as surviving.
pub const CHILD_TERM_GRACE: Duration = Duration::from_secs(2);

/// Poll interval while waiting for `SIGTERM`'d children to exit.
const CHILD_TERM_POLL: Duration = Duration::from_millis(50);

/// Verify each recorded child against a fresh process snapshot after the parent
/// CLI has exited, send `SIGTERM` ONLY to entries that pass triple verification
/// (`pgid == parent_pid`, identical non-empty `start_token`, and identical
/// `command` — preventing PID-reuse mis-signalling), wait up to `grace` for
/// them to exit, and return exact `terminated` vs `surviving` lists using safe
/// `pid + basename` labels.
pub async fn terminate_verified_children<F>(
    cache: &ProcessTableCache,
    parent_pid: u32,
    targets: &[ChildProcess],
    grace: Duration,
    mut send_sigterm: F,
) -> ChildTerminationOutcome
where
    F: FnMut(u32),
{
    if targets.is_empty() {
        return ChildTerminationOutcome::default();
    }
    let Some(procs) = cache.fresh_snapshot().await else {
        return ChildTerminationOutcome {
            terminated: Vec::new(),
            surviving: targets.iter().map(ChildProcess::safe_label).collect(),
        };
    };

    let (mut terminated, mut surviving, to_signal) =
        classify_children_for_sigterm(parent_pid, targets, &procs, |pid| cache.start_token(pid));
    if to_signal.is_empty() {
        return ChildTerminationOutcome { terminated, surviving };
    }

    for target in &to_signal {
        send_sigterm(target.pid);
    }

    let deadline = Instant::now() + grace;
    let mut remaining: Vec<&ChildProcess> = to_signal;
    loop {
        let sleep_for = deadline.saturating_duration_since(Instant::now()).min(CHILD_TERM_POLL);
        if !sleep_for.is_zero() {
            tokio::time::sleep(sleep_for).await;
        }
        let Some(procs) = cache.fresh_snapshot().await else {
            surviving.extend(remaining.iter().map(|t| t.safe_label()));
            break;
        };
        let by_pid: HashMap<u32, &ProcessInfo> = procs.iter().map(|p| (p.pid, p)).collect();
        let mut still_alive = Vec::new();
        for target in remaining {
            let live = by_pid.get(&target.pid).copied();
            let confirmed_gone = match live {
                None => true,
                Some(_) => match (target.start_token.as_deref(), cache.start_token(target.pid).as_deref()) {
                    (Some(expected), Some(actual)) if !expected.is_empty() && !actual.is_empty() => actual != expected,
                    _ => false,
                },
            };
            if confirmed_gone {
                terminated.push(target.safe_label());
            } else {
                still_alive.push(target);
            }
        }
        if still_alive.is_empty() || Instant::now() >= deadline {
            surviving.extend(still_alive.iter().map(|t| t.safe_label()));
            break;
        }
        remaining = still_alive;
    }

    ChildTerminationOutcome { terminated, surviving }
}

fn classify_children_for_sigterm<'a, T>(
    parent_pid: u32,
    targets: &'a [ChildProcess],
    procs: &[ProcessInfo],
    mut read_start_token: T,
) -> (Vec<String>, Vec<String>, Vec<&'a ChildProcess>)
where
    T: FnMut(u32) -> Option<String>,
{
    let by_pid: HashMap<u32, &ProcessInfo> = procs.iter().map(|p| (p.pid, p)).collect();
    let mut terminated = Vec::new();
    let mut surviving = Vec::new();
    let mut to_signal = Vec::new();
    for target in targets {
        let Some(live) = by_pid.get(&target.pid).copied() else {
            terminated.push(target.safe_label());
            continue;
        };
        let live_token = read_start_token(target.pid);
        if triple_matches(parent_pid, target, live, live_token.as_deref()) {
            to_signal.push(target);
        } else {
            surviving.push(target.safe_label());
        }
    }
    (terminated, surviving, to_signal)
}

fn triple_matches(parent_pid: u32, target: &ChildProcess, live: &ProcessInfo, live_token: Option<&str>) -> bool {
    let Some(expected_token) = target.start_token.as_deref().filter(|s| !s.is_empty()) else {
        return false;
    };
    let Some(actual_token) = live_token.filter(|s| !s.is_empty()) else {
        return false;
    };
    parent_pid > 1
        && target.pgid == parent_pid
        && live.pgid == parent_pid
        && actual_token == expected_token
        && live.command == target.command
}

/// Snapshot of `(pid, start_token)` for descendant processes already alive
/// during agent startup (before the first turn begins).
///
/// Used to narrow the idle child-block ceiling (`DROPPEN_IDLE_CHILD_BLOCK_MAX_MS`)
/// strictly to startup-era processes (e.g. unrecognized MCP server wrappers) so
/// long-running background commands spawned *during* a turn are never ended by
/// the fallback ceiling (N3).
#[derive(Debug, Clone, Default)]
pub struct StartupChildren {
    entries: HashSet<(u32, Option<String>)>,
}

impl StartupChildren {
    /// Build a startup snapshot from discovered child processes.
    pub fn from_processes(list: &[ChildProcess]) -> Self {
        Self {
            entries: list
                .iter()
                .filter(|c| c.start_token.is_some())
                .map(|c| (c.pid, c.start_token.clone()))
                .collect(),
        }
    }

    /// Returns `true` iff `list` is non-empty and EVERY process in `list` was
    /// either directly present in the pre-first-turn startup snapshot (verified
    /// by both PID and `start_token`) OR is a descendant of such a verified
    /// startup-era process in `list` (for example a late-spawned `node` child
    /// under a startup `npm exec` wrapper, R3-C).
    pub fn all_are_startup(&self, list: &[ChildProcess]) -> bool {
        if list.is_empty() {
            return false;
        }
        let by_pid: HashMap<u32, &ChildProcess> = list.iter().map(|c| (c.pid, c)).collect();
        list.iter().all(|child| {
            let mut cur = child;
            let mut visited = HashSet::new();
            loop {
                if !visited.insert(cur.pid) {
                    return false;
                }
                if cur.start_token.is_some() && self.entries.contains(&(cur.pid, cur.start_token.clone())) {
                    return true;
                }
                match by_pid.get(&cur.ppid) {
                    Some(parent) => cur = parent,
                    None => return false,
                }
            }
        })
    }
}

/// Capture every live descendant of `cli_pid` right before the first turn starts
/// so the idle child-block ceiling only applies to startup-era children (N3).
pub async fn capture_startup_children(cache: &ProcessTableCache, cli_pid: u32) -> Option<StartupChildren> {
    if cli_pid <= 1 {
        return None;
    }
    let processes = cache.uncached_snapshot().await?;
    let mut children = non_mcp_descendants_in(cli_pid, &processes, &[]);
    for child in &mut children {
        child.start_token = cache.start_token(child.pid);
    }
    Some(StartupChildren::from_processes(&children))
}

/// User-visible notice explaining that an idle agent retired after reaching the
/// startup child-process ceiling (`DROPPEN_IDLE_CHILD_BLOCK_MAX_MS`, N3).
pub fn format_child_ceiling_notice(cap: Duration, summary: &str) -> String {
    let wait = if cap.as_secs() >= 60 && cap.as_secs() % 60 == 0 {
        let mins = cap.as_secs() / 60;
        if mins == 1 {
            "1 minute".to_string()
        } else {
            format!("{mins} minutes")
        }
    } else if cap.as_secs() >= 1 && cap.subsec_millis() == 0 {
        let secs = cap.as_secs();
        if secs == 1 {
            "1 second".to_string()
        } else {
            format!("{secs} seconds")
        }
    } else {
        format!("{}ms", cap.as_millis())
    };
    format!("Stopped idle agent after waiting {wait} for startup child processes ({summary}).")
}

/// List live non-MCP descendant processes (or process-group members) under
/// `cli_pid`, or `Err(())` when `cli_pid <= 1` or the process table cannot be
/// read.
pub async fn list_non_mcp_descendants(
    cache: &ProcessTableCache,
    cli_pid: u32,
    json_config_files: Vec<PathBuf>,
    extra_specs: &[McpSpec],
) -> Result<Vec<ChildProcess>, ()> {
    list_non_mcp_descendants_inner(cache, cli_pid, json_config_files, extra_specs, None).await
}

/// Like [`list_non_mcp_descendants`], but requires a process snapshot taken at
/// or after `min_at` so idle-exit checks never reuse a pre-turn cached snapshot.
pub async fn list_non_mcp_descendants_since(
    cache: &ProcessTableCache,
    cli_pid: u32,
    json_config_files: Vec<PathBuf>,
    extra_specs: &[McpSpec],
    min_at: Instant,
) -> Result<Vec<ChildProcess>, ()> {
    list_non_mcp_descendants_inner(cache, cli_pid, json_config_files, extra_specs, Some(min_at)).await
}

async fn list_non_mcp_descendants_inner(
    cache: &ProcessTableCache,
    cli_pid: u32,
    json_config_files: Vec<PathBuf>,
    extra_specs: &[McpSpec],
    min_at: Option<Instant>,
) -> Result<Vec<ChildProcess>, ()> {
    if cli_pid <= 1 {
        tracing::warn!(cli_pid, "invalid cli_pid during descendant probe");
        return Err(());
    }
    let Some(processes) = (match min_at {
        Some(since) => cache.snapshot_since(since).await,
        None => cache.snapshot().await,
    }) else {
        return Err(());
    };
    let mut configured = cache.load_json_mcp_specs(json_config_files).await;
    configured.extend(extra_specs.iter().cloned());
    let mut children = non_mcp_descendants_in(cli_pid, &processes, &configured);
    for child in &mut children {
        child.start_token = cache.start_token(child.pid);
    }
    Ok(children)
}

/// Pure testable core returning whether `cli_pid` has any non-MCP descendants.
///
/// Fails closed when `cli_pid <= 1`.
pub fn has_non_mcp_descendants_in(
    cli_pid: u32,
    processes: &[ProcessInfo],
    configured: &[McpSpec],
) -> bool {
    if cli_pid <= 1 {
        return true;
    }
    !non_mcp_descendants_in(cli_pid, processes, configured).is_empty()
}

/// Pure testable core listing every live non-MCP direct child or process-group
/// member under `cli_pid`.
pub fn non_mcp_descendants_in(
    cli_pid: u32,
    processes: &[ProcessInfo],
    configured: &[McpSpec],
) -> Vec<ChildProcess> {
    let mut children_by_ppid: HashMap<u32, Vec<&ProcessInfo>> = HashMap::new();
    for proc in processes {
        children_by_ppid.entry(proc.ppid).or_default().push(proc);
    }

    let mut non_mcp: Vec<ChildProcess> = Vec::new();
    let mut seen_non_mcp: HashSet<u32> = HashSet::new();
    let mut mcp_roots: VecDeque<u32> = VecDeque::new();
    if let Some(direct) = children_by_ppid.get(&cli_pid) {
        for child in direct {
            if is_mcp_process(&child.command, configured) {
                mcp_roots.push_back(child.pid);
            } else if seen_non_mcp.insert(child.pid) {
                non_mcp.push(ChildProcess {
                    pid: child.pid,
                    ppid: child.ppid,
                    pgid: child.pgid,
                    start_token: None,
                    command: child.command.clone(),
                });
            }
        }
    }

    // Mark every process inside an MCP server's own subtree (e.g. `npx` ->
    // `node` -> headless browser) so reparented/process-group checks below
    // ignore MCP helpers while still catching detached background jobs that
    // remained in `cli_pid`'s process group.
    let mut mcp_subtree: HashSet<u32> = HashSet::new();
    while let Some(pid) = mcp_roots.pop_front() {
        if !mcp_subtree.insert(pid) {
            continue;
        }
        if let Some(kids) = children_by_ppid.get(&pid) {
            for kid in kids {
                mcp_roots.push_back(kid.pid);
            }
        }
    }

    for proc in processes {
        if proc.pid == cli_pid || proc.pgid != cli_pid || mcp_subtree.contains(&proc.pid) {
            continue;
        }
        if !is_mcp_process(&proc.command, configured) && seen_non_mcp.insert(proc.pid) {
            non_mcp.push(ChildProcess {
                pid: proc.pid,
                ppid: proc.ppid,
                pgid: proc.pgid,
                start_token: None,
                command: proc.command.clone(),
            });
        }
    }
    non_mcp.sort_by_key(|c| c.pid);
    non_mcp
}

fn load_json_mcp_specs_cached(
    cache: &Mutex<HashMap<PathBuf, CachedSpecs>>,
    files: &[PathBuf],
) -> Vec<McpSpec> {
    let mut specs = Vec::new();
    for file in files {
        let stamp = std::fs::metadata(file)
            .ok()
            .and_then(|meta| meta.modified().ok().map(|m| (m, meta.len())));
        if let Some(cached) = cache
            .lock()
            .expect("mcp spec cache poisoned")
            .get(file)
            .filter(|entry| entry.stamp == stamp)
        {
            specs.extend(cached.specs.iter().cloned());
            continue;
        }
        let parsed = match stamp {
            Some(_) => std::fs::read_to_string(file)
                .ok()
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                .map(|value| {
                    let mut out = Vec::new();
                    collect_mcp_specs_from_json(&value, &mut out);
                    out
                })
                .unwrap_or_default(),
            None => Vec::new(),
        };
        specs.extend(parsed.iter().cloned());
        let mut guard = cache.lock().expect("mcp spec cache poisoned");
        if guard.len() >= 256 {
            guard.clear();
        }
        guard.insert(file.clone(), CachedSpecs { stamp, specs: parsed });
    }
    specs
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path).trim_start_matches('-')
}

#[cfg(test)]
mod tests;
