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

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use droppen_base::procs::ProcessInfo;
use futures_util::future::BoxFuture;
use serde_json::Value;

use crate::StdioMcpServer;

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

/// One configured stdio MCP server command read from MCP configuration files or
/// injected [`StdioMcpServer`] descriptors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpSpec {
    /// Executable path or name (e.g. `droppen-server`, `npx`, `node`, `docker`).
    pub command: String,
    /// Distinctive non-flag arguments after skipping generic subcommands and
    /// flag values (e.g. `["mcp-agents"]`, `["ghcr.io/github/github-mcp-server"]`).
    pub identifying_args: Vec<String>,
}

impl McpSpec {
    /// Construct a spec from a command and its raw argument vector.
    pub fn from_command_and_args(command: impl Into<String>, args: &[String]) -> Self {
        let command = command.into();
        let spec_bin = basename(&command).to_ascii_lowercase();
        let raw_args: Vec<&str> = args.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
        let identifying_args = extract_identifying_args(&spec_bin, &raw_args);
        Self {
            command,
            identifying_args,
        }
    }

    /// Construct a spec from a host-injected [`StdioMcpServer`].
    pub fn from_stdio_server(server: &StdioMcpServer) -> Self {
        Self::from_command_and_args(server.command.to_string_lossy().into_owned(), &server.args)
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

/// Extract configured MCP specs from a parsed JSON document (`mcpServers` and
/// `projects.*.mcpServers`).
pub fn collect_mcp_specs_from_json(value: &Value, out: &mut Vec<McpSpec>) {
    if let Some(servers) = value.get("mcpServers").and_then(Value::as_object) {
        for server in servers.values() {
            push_server_spec(server, out);
        }
    }
    if let Some(projects) = value.get("projects").and_then(Value::as_object) {
        for project in projects.values() {
            if let Some(servers) = project.get("mcpServers").and_then(Value::as_object) {
                for server in servers.values() {
                    push_server_spec(server, out);
                }
            }
        }
    }
}

/// Parse Codex's `[mcp_servers.<name>]` entries from a TOML file (`config.toml`)
/// using the full TOML parser (supporting multiline `args`, single-quoted
/// strings, quoted dotted server names, and inline tables).
pub fn collect_mcp_specs_from_codex_toml(path: &Path) -> Vec<McpSpec> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    collect_mcp_specs_from_codex_toml_str(&raw)
}

/// Parse Codex's `mcp_servers` table from a TOML string.
pub fn collect_mcp_specs_from_codex_toml_str(raw: &str) -> Vec<McpSpec> {
    let Ok(parsed) = toml::from_str::<toml::Value>(raw) else {
        return Vec::new();
    };
    let Some(servers) = parsed.get("mcp_servers").and_then(toml::Value::as_table) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for server in servers.values() {
        let Some(table) = server.as_table() else {
            continue;
        };
        let Some(command) = table
            .get("command")
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let args: Vec<String> = table
            .get("args")
            .and_then(toml::Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(toml::Value::as_str)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        out.push(McpSpec::from_command_and_args(command, &args));
    }
    out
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

fn push_server_spec(server: &Value, out: &mut Vec<McpSpec>) {
    let Some(command) = server.get("command").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
        return;
    };
    let raw_args: Vec<&str> = server
        .get("args")
        .and_then(Value::as_array)
        .map(|args| {
            args.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let spec_bin = basename(command).to_ascii_lowercase();
    let identifying_args = extract_identifying_args(&spec_bin, &raw_args);
    out.push(McpSpec {
        command: command.to_string(),
        identifying_args,
    });
}

fn extract_identifying_args(spec_bin: &str, args: &[&str]) -> Vec<String> {
    // For shell-wrapped MCP servers (`sh -c "/opt/mcp.sh"`), keep the script
    // argument directly after `-c`/`-lc`/`-ic`.
    if is_shell_binary(spec_bin) {
        let mut iter = args.iter();
        while let Some(&arg) = iter.next() {
            if matches!(arg, "-c" | "-lc" | "-ic") {
                if let Some(&script) = iter.next() {
                    return vec![script.to_string()];
                }
            }
        }
    }

    let mut non_flag = Vec::new();
    let mut distinctive = Vec::new();
    let mut skip_next = false;
    for &arg in args {
        if skip_next {
            skip_next = false;
            continue;
        }
        if arg.starts_with('-') {
            if flag_takes_separate_value(arg) {
                skip_next = true;
            }
            continue;
        }
        if looks_like_env_assignment(arg) {
            continue;
        }
        non_flag.push(arg.to_string());
        if !is_generic_subcommand(arg) {
            distinctive.push(arg.to_string());
        }
    }
    if !distinctive.is_empty() {
        distinctive
    } else {
        non_flag
    }
}

fn flag_takes_separate_value(flag: &str) -> bool {
    if flag.contains('=') {
        return false;
    }
    matches!(
        flag,
        "-e" | "--env"
            | "-v"
            | "--volume"
            | "-p"
            | "--port"
            | "-w"
            | "--workdir"
            | "-u"
            | "--user"
            | "--name"
            | "--network"
            | "--entrypoint"
            | "--directory"
            | "--cwd"
            | "--project"
            | "--from"
            | "--with"
            | "--package"
            | "-C"
    )
}

fn looks_like_env_assignment(arg: &str) -> bool {
    let Some((key, _)) = arg.split_once('=') else {
        return false;
    };
    !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn is_generic_subcommand(arg: &str) -> bool {
    matches!(
        arg.to_ascii_lowercase().as_str(),
        "run" | "exec" | "start" | "dlx" | "x" | "run-script" | "serve" | "stdio"
    )
}

/// Whether `command` looks like an MCP server process (either explicitly
/// configured or matching standard MCP server invocation patterns).
///
/// Interactive/subcommand shells (`sh -c ...`, `bash -c ...`, `zsh -c ...`) are
/// checked BEFORE non-shell configured specs and BEFORE heuristic patterns, so
/// a background Bash command whose body happens to contain `"docker run"` or
/// `"mcp"` is treated as non-MCP work unless a shell MCP spec explicitly
/// matches it.
pub fn is_mcp_process(command: &str, configured: &[McpSpec]) -> bool {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return false;
    }
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    let Some(first) = tokens.first() else {
        return false;
    };
    let bin = basename(first).to_ascii_lowercase();
    let is_shell_c = is_shell_binary(&bin) && tokens.iter().skip(1).any(|t| *t == "-c" || *t == "-lc" || *t == "-ic");

    // 1. Explicit match against configured stdio MCP servers.
    //    If this process is a shell `-c` invocation, ONLY match specs whose own
    //    executable is a shell — never let a non-shell spec (`docker`, `uv`)
    //    match a background Bash body.
    for spec in configured {
        let spec_bin = basename(&spec.command).to_ascii_lowercase();
        if is_shell_c && !is_shell_binary(&spec_bin) {
            continue;
        }
        if matches_spec(trimmed, &tokens, spec) {
            return true;
        }
    }

    // 2. Shell `-c` invocations belong to Bash/Monitor tools unless explicitly
    //    configured as a shell MCP server above.
    if is_shell_c {
        return false;
    }

    // 3. Heuristic match for Droppen / plugin / third-party MCP servers.
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("mcp-agents")
        || lower.contains("mcp-server")
        || lower.contains("mcp_server")
        || lower.contains("modelcontextprotocol")
        || lower.contains("fastmcp")
    {
        return true;
    }
    tokens.iter().any(|tok| {
        let t = tok.to_ascii_lowercase();
        // Skip URLs so `curl https://example.test/uv/run/my-mcp` is never
        // mistaken for an MCP server process.
        if t.contains("://") {
            return false;
        }
        let base = basename(&t);
        // Strip npm/npx version tags like `chrome-devtools-mcp@latest` or `@scope/foo-mcp@1.2.3`.
        let base_no_ver = match base.rsplit_once('@') {
            Some((prefix, _)) if !prefix.is_empty() => prefix,
            _ => base,
        };
        base_no_ver == "mcp"
            || base_no_ver.ends_with("-mcp")
            || base_no_ver.ends_with("_mcp")
            || base_no_ver.starts_with("mcp-")
            || base_no_ver.starts_with("mcp_")
            || t.contains("/mcp/")
            || t.contains("/mcp-")
            || t.contains("-mcp/")
    })
}

fn effective_exec_basename<'a>(tokens: &[&'a str]) -> Option<&'a str> {
    let first = *tokens.first()?;
    let bin = basename(first);
    if bin.eq_ignore_ascii_case("env") {
        for &tok in tokens.iter().skip(1) {
            if tok.starts_with('-') || looks_like_env_assignment(tok) {
                continue;
            }
            return Some(basename(tok));
        }
    }
    Some(bin)
}

fn is_script_interpreter(bin: &str) -> bool {
    let lower = bin.to_ascii_lowercase();
    is_shell_binary(&lower)
        || matches!(
            lower.as_str(),
            "python" | "python3" | "node" | "ruby" | "perl" | "deno" | "bun"
        )
        || lower.starts_with("python3.")
}

fn matches_spec(command: &str, tokens: &[&str], spec: &McpSpec) -> bool {
    let spec_bin = basename(&spec.command);
    if spec_bin.is_empty() {
        return false;
    }
    let Some(cmd_bin) = effective_exec_basename(tokens) else {
        return false;
    };
    let direct_match = cmd_bin.eq_ignore_ascii_case(spec_bin);
    let (matched_exec, arg_start) = if direct_match {
        (true, 1usize)
    } else if is_script_interpreter(cmd_bin) && !is_generic_runtime(spec_bin) {
        let mut found = None;
        for (idx, &tok) in tokens.iter().enumerate().skip(1) {
            if tok.starts_with('-') {
                continue;
            }
            let script_matches = if spec.command.contains('/') {
                tok == spec.command || tok.ends_with(&format!("/{}", spec.command.trim_start_matches('/')))
            } else {
                basename(tok).eq_ignore_ascii_case(spec_bin)
            };
            if script_matches {
                found = Some(idx + 1);
            }
            break;
        }
        match found {
            Some(next_idx) => (true, next_idx),
            None => (false, 1),
        }
    } else {
        (false, 1)
    };
    if !matched_exec {
        return false;
    }
    if spec.identifying_args.is_empty() {
        return !is_generic_runtime(spec_bin);
    }
    if direct_match && is_shell_binary(&spec_bin.to_ascii_lowercase()) {
        return spec.identifying_args.iter().all(|arg| command.contains(arg.as_str()));
    }
    spec.identifying_args.iter().all(|arg| {
        tokens.iter().skip(arg_start).any(|tok| {
            *tok == arg.as_str()
                || tok.ends_with(&format!("/{arg}"))
                || basename(tok) == basename(arg) && arg.contains('/') && tok.ends_with(arg.as_str())
        })
    })
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path).trim_start_matches('-')
}

fn is_shell_binary(bin: &str) -> bool {
    matches!(bin, "sh" | "bash" | "zsh" | "dash" | "fish" | "ksh")
}

fn is_generic_runtime(bin: &str) -> bool {
    let lower = bin.to_ascii_lowercase();
    is_shell_binary(&lower)
        || matches!(
            lower.as_str(),
            "node"
                | "python"
                | "python3"
                | "ruby"
                | "perl"
                | "npx"
                | "npm"
                | "pnpm"
                | "uvx"
                | "uv"
                | "bun"
                | "deno"
                | "env"
                | "docker"
                | "podman"
                | "kubectl"
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn proc(pid: u32, ppid: u32, pgid: u32, command: &str) -> ProcessInfo {
        ProcessInfo {
            pid,
            ppid,
            pgid,
            command: command.to_string(),
        }
    }

    #[test]
    fn mcp_servers_and_their_subtrees_do_not_block_retirement() {
        let configured = vec![McpSpec {
            command: "/usr/local/bin/python3".into(),
            identifying_args: vec!["custom_tool_bridge.py".into()],
        }];
        let procs = vec![
            proc(100, 99, 100, "codex app-server"),
            proc(101, 100, 100, "/Applications/Droppen.app/Contents/MacOS/droppen-server mcp-agents"),
            proc(102, 100, 100, "tool-cli mcp"),
            proc(103, 100, 100, "npm exec chrome-devtools-mcp"),
            proc(104, 103, 100, "node /cache/chrome-devtools-mcp/index.js"),
            proc(105, 104, 100, "/Applications/Chromium --headless"),
            proc(106, 100, 100, "/usr/local/bin/python3 /opt/custom_tool_bridge.py"),
        ];
        assert!(!has_non_mcp_descendants_in(100, &procs, &configured));
    }

    #[test]
    fn non_mcp_child_or_reparented_pgid_member_blocks_retirement() {
        let with_sleep = vec![
            proc(100, 99, 100, "codex app-server"),
            proc(101, 100, 100, "droppen-server mcp-agents"),
            proc(102, 100, 100, "sleep 60"),
        ];
        assert!(has_non_mcp_descendants_in(100, &with_sleep, &[]));

        let with_reparented = vec![
            proc(100, 99, 100, "acp-agent"),
            proc(101, 100, 100, "droppen-server mcp-agents"),
            proc(105, 1, 100, "tail -f /tmp/build.log"),
        ];
        assert!(has_non_mcp_descendants_in(100, &with_reparented, &[]));
    }

    #[tokio::test]
    async fn process_list_failure_and_invalid_pid_fail_closed() {
        let failing = ProcessTableCache::with_lister(Arc::new(|| Box::pin(async { None })));
        let empty = ProcessTableCache::with_lister(Arc::new(|| Box::pin(async { Some(Vec::new()) })));
        assert!(list_non_mcp_descendants(&failing, 12345, Vec::new(), &[]).await.is_err());
        assert!(list_non_mcp_descendants(&empty, 0, Vec::new(), &[]).await.is_err());
        assert!(list_non_mcp_descendants(&empty, 1, Vec::new(), &[]).await.is_err());
        assert!(has_non_mcp_descendants_in(0, &[], &[]));
        assert!(has_non_mcp_descendants_in(1, &[], &[]));
    }

    #[test]
    fn codex_toml_mcp_specs_are_parsed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            r#"
model = "o3"

[mcp_servers.bridge]
command = "/opt/bin/python3"
args = ["/opt/custom_bridge.py", "--stdio"]
"#,
        )
        .expect("write");
        let specs = collect_mcp_specs_from_codex_toml(&path);
        assert_eq!(specs.len(), 1);
        assert!(is_mcp_process("/opt/bin/python3 /opt/custom_bridge.py --stdio", &specs));
        assert!(!is_mcp_process("/opt/bin/python3 /tmp/other.py", &specs));
    }

    #[test]
    fn shebang_script_and_docker_specs_match_precisely() {
        let mut specs = Vec::new();
        collect_mcp_specs_from_json(
            &json!({
                "mcpServers": {
                    "gh": {
                        "command": "docker",
                        "args": ["run", "-i", "--rm", "ghcr.io/example/gh-mcp-server"]
                    },
                    "py_script": {
                        "command": "/Users/ada/bin/server.py",
                        "args": ["--stdio"]
                    }
                }
            }),
            &mut specs,
        );
        assert!(is_mcp_process("docker run -i --rm ghcr.io/example/gh-mcp-server", &specs));
        assert!(!is_mcp_process("docker run --rm postgres:16", &specs));
        assert!(is_mcp_process("python3 -u /Users/ada/bin/server.py --stdio", &specs));
        assert!(!is_mcp_process("python3 /tmp/user_job.py", &specs));
    }

    #[test]
    fn child_label_strips_all_arguments_and_secrets() {
        let curl = child_label(
            1234,
            "/usr/bin/curl -H \"Authorization: Bearer ghp_secret123456\" https://alice:hunter2@db.example/api",
        );
        assert_eq!(curl, "pid 1234: curl");
        assert!(!curl.contains("ghp_secret123456"));
        assert!(!curl.contains("hunter2"));
        assert_eq!(child_label(42, "-bash -c 'export TOKEN=xyz'"), "pid 42: bash");
        assert_eq!(child_label(43, ""), "pid 43: unknown");
    }

    #[tokio::test]
    async fn terminate_verified_children_checks_pgid_start_token_and_command() {
        let parent_pid = 1000;
        let targets = vec![
            ChildProcess {
                pid: 10_001,
                ppid: parent_pid,
                pgid: parent_pid,
                start_token: Some("tok-gone".into()),
                command: "echo done".into(),
            },
            ChildProcess {
                pid: 1001,
                ppid: parent_pid,
                pgid: parent_pid,
                start_token: Some("tok-1001".into()),
                command: "sleep 60".into(),
            },
            ChildProcess {
                pid: 1002,
                ppid: parent_pid,
                pgid: parent_pid,
                start_token: Some("tok-1002-old".into()),
                command: "npm run dev".into(),
            },
            ChildProcess {
                pid: 1003,
                ppid: parent_pid,
                pgid: parent_pid,
                start_token: Some("tok-1003".into()),
                command: "tail -f app.log".into(),
            },
            ChildProcess {
                pid: 1004,
                ppid: parent_pid,
                pgid: 1004,
                start_token: Some("tok-1004".into()),
                command: "nohup server".into(),
            },
            ChildProcess {
                pid: 1005,
                ppid: parent_pid,
                pgid: parent_pid,
                start_token: Some("tok-1005".into()),
                command: "stubborn-worker --token=secret".into(),
            },
            ChildProcess {
                pid: 1006,
                ppid: parent_pid,
                pgid: parent_pid,
                start_token: Some("tok-1006".into()),
                command: "mystery-job".into(),
            },
            ChildProcess {
                pid: 1007,
                ppid: parent_pid,
                pgid: parent_pid,
                start_token: Some("tok-1007".into()),
                command: "node dev-server.js".into(),
            },
        ];

        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls_for_lister = calls.clone();
        let cache = ProcessTableCache::with_lister_and_tokens(
            Arc::new(move || {
                let n = calls_for_lister.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Box::pin(async move {
                    let mut list = vec![
                        proc(1002, 1, parent_pid, "npm run dev"),
                        proc(1003, 1, parent_pid, "unrelated-daemon"),
                        proc(1004, 1, 1004, "nohup server"),
                        proc(1005, 1, parent_pid, "stubborn-worker --token=secret"),
                        proc(1006, 1, parent_pid, "mystery-job"),
                        proc(
                            1007,
                            1,
                            if n == 0 { parent_pid } else { 1007 },
                            if n == 0 { "node dev-server.js" } else { "node shutting-down" },
                        ),
                    ];
                    if n == 0 {
                        list.push(proc(1001, 1, parent_pid, "sleep 60"));
                    }
                    Some(list)
                })
            }),
            Arc::new(|pid| match pid {
                1001 => Some("tok-1001".into()),
                1002 => Some("tok-1002-REUSED".into()),
                1003 => Some("tok-1003".into()),
                1004 => Some("tok-1004".into()),
                1005 => Some("tok-1005".into()),
                1006 => None,
                1007 => Some("tok-1007".into()),
                _ => None,
            }),
        );

        let mut signalled = Vec::new();
        let outcome = terminate_verified_children(
            &cache,
            parent_pid,
            &targets,
            Duration::from_millis(120),
            |pid| signalled.push(pid),
        )
        .await;

        assert_eq!(signalled, vec![1001, 1005, 1007]);
        assert_eq!(outcome.terminated, vec!["pid 10001: echo", "pid 1001: sleep"]);
        assert_eq!(
            outcome.surviving,
            vec![
                "pid 1002: npm",
                "pid 1003: tail",
                "pid 1004: nohup",
                "pid 1006: mystery-job",
                "pid 1005: stubborn-worker",
                "pid 1007: node",
            ]
        );
        for entry in outcome.terminated.iter().chain(outcome.surviving.iter()) {
            assert!(!entry.contains("secret"));
            assert!(!entry.contains("--token"));
        }
    }

    #[test]
    fn codex_toml_parser_handles_multiline_args_single_quotes_dotted_keys_and_inline_tables() {
        let raw = r#"
[mcp_servers.alpha]
command = 'npx'
args = [
  "-y",
  "chrome-devtools-mcp@latest",
]

[mcp_servers."org.custom.bridge"]
command = "/usr/local/bin/node"
args = ["/opt/tools/bridge.mjs", "--stdio"]

[mcp_servers]
inline_srv = { command = "uv", args = ["run", "custom-tool"] }
"#;
        let specs = collect_mcp_specs_from_codex_toml_str(raw);
        assert_eq!(specs.len(), 3, "parsed specs: {specs:?}");
        assert!(is_mcp_process("npx -y chrome-devtools-mcp@latest", &specs));
        assert!(is_mcp_process("npx chrome-devtools-mcp@latest", &[]));
        assert!(is_mcp_process("node /opt/tools/bridge.mjs --stdio", &specs));
        assert!(is_mcp_process("uv run custom-tool", &specs));
        assert!(!is_mcp_process("node /tmp/user-dev-server.js", &specs));
    }

    #[test]
    fn unrelated_processes_in_other_groups_are_ignored() {
        let procs = vec![
            proc(100, 1, 100, "claude"),
            proc(200, 1, 200, "sleep 300"),
            proc(201, 200, 200, "python3 worker.py"),
        ];
        assert!(non_mcp_descendants_in(100, &procs, &[]).is_empty());
    }

    #[test]
    fn shell_c_background_commands_are_not_falsely_matched_by_non_shell_specs_or_mcp_keywords() {
        let specs = vec![
            McpSpec::from_command_and_args("docker", &["run".into(), "-i".into(), "ghcr.io/org/tool".into()]),
            McpSpec::from_command_and_args("uv", &["run".into(), "my-mcp".into()]),
            McpSpec::from_command_and_args("/bin/sh", &["-c".into(), "/opt/my-mcp.sh".into()]),
        ];
        // L2 regressions restored from PR #773:
        assert!(!is_mcp_process("/bin/zsh -c \"docker run -i ghcr.io/org/tool\"", &specs));
        assert!(!is_mcp_process("curl https://example.test/uv/run/my-mcp", &specs));
        assert!(!is_mcp_process("/bin/sh -c \"sleep 60\"", &specs));
        assert!(!is_mcp_process("/bin/sh -c \"echo mcp-server && sleep 60\"", &specs));
        // Explicit shell MCP server still matches:
        assert!(is_mcp_process("/bin/sh -c /opt/my-mcp.sh", &specs));
        // Shebang / interpreter bridge script matches its spec:
        let bridge_specs = vec![McpSpec::from_command_and_args("/opt/tools/bridge.mjs", &[])];
        assert!(is_mcp_process("node /opt/tools/bridge.mjs", &bridge_specs));
    }

    #[test]
    fn startup_children_matches_only_pre_first_turn_processes_by_pid_and_token() {
        let s1 = ChildProcess {
            pid: 501,
            ppid: 500,
            pgid: 500,
            start_token: Some("tok-501".into()),
            command: "npm exec custom-mcp".into(),
        };
        let late_grandchild = ChildProcess {
            pid: 511,
            ppid: 501,
            pgid: 500,
            start_token: Some("tok-511".into()),
            command: "node /opt/custom-mcp.js".into(),
        };
        let turn_child = ChildProcess {
            pid: 502,
            ppid: 500,
            pgid: 500,
            start_token: Some("tok-502".into()),
            command: "python3 train.py".into(),
        };
        let reused_pid = ChildProcess {
            pid: 501,
            ppid: 500,
            pgid: 500,
            start_token: Some("tok-501-reused".into()),
            command: "sleep 300".into(),
        };
        let missing_token = ChildProcess {
            pid: 501,
            ppid: 500,
            pgid: 500,
            start_token: None,
            command: "node /opt/custom-mcp.js".into(),
        };
        let snapshot = StartupChildren::from_processes(&[s1.clone()]);
        assert!(snapshot.all_are_startup(&[s1.clone()]), "exact startup child matches");
        assert!(
            snapshot.all_are_startup(&[s1.clone(), late_grandchild.clone()]),
            "R3-C: late-spawned descendant of verified startup child counts as startup-era"
        );
        assert!(
            !snapshot.all_are_startup(&[reused_pid.clone(), late_grandchild]),
            "R3-C: descendant of reused PID must NOT count as startup-era"
        );
        assert!(!snapshot.all_are_startup(&[]), "empty list does not trigger ceiling");
        assert!(
            !snapshot.all_are_startup(&[s1.clone(), turn_child.clone()]),
            "presence of any turn-spawned child prevents ceiling"
        );
        assert!(!snapshot.all_are_startup(&[turn_child]), "turn-spawned child alone never triggers");
        assert!(!snapshot.all_are_startup(&[reused_pid]), "PID reuse with different token never matches");
        assert!(!snapshot.all_are_startup(&[missing_token]), "missing start_token fails closed");
        assert_eq!(
            format_child_ceiling_notice(Duration::from_secs(1800), "pid 501: node"),
            "Stopped idle agent after waiting 30 minutes for startup child processes (pid 501: node)."
        );
    }
}
