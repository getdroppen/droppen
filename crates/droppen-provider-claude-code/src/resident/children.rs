//! OS-level fallback detecting non-MCP descendant processes under a Claude
//! resident's PID.
//!
//! Claude Code spawns stdio MCP servers (such as Droppen's own
//! `droppen-server mcp-agents` and any user-configured MCP servers) that stay
//! alive for the lifetime of the CLI process. Those are expected idle children
//! and must NOT block retirement. Any other live child or process-group member
//! (e.g. a silent background shell, `Monitor` script, `sleep`, or test runner
//! whose events were missed across a replay gap) indicates real background work
//! and keeps the resident alive until it exits.
//!
//! Fails closed: if `cli_pid <= 1` or the process table cannot be read (for
//! example `ps` fails, times out, or is absent in a minimal container), this
//! module treats the resident as having active non-MCP children so background
//! work is never killed on a probe failure.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use droppen_base::procs::ProcessInfo;
use droppen_instance::paths::Paths;
use futures_util::future::BoxFuture;
use serde_json::Value;

/// How long a successful `ps` snapshot is shared across concurrent residents
/// (avoiding a `ps` fork storm at boot or simultaneous idle checks).
const SNAPSHOT_TTL: Duration = Duration::from_secs(2);

/// How long a failed `ps` probe is cached so a broken `ps` is neither hammered
/// by every resident in a boot wave nor stuck stale for long.
const ERROR_SNAPSHOT_TTL: Duration = Duration::from_millis(500);

/// Pluggable process-table snapshot provider (defaults to
/// [`droppen_base::procs::list_processes`]; overridable in tests).
pub(super) type ProcessLister = Arc<dyn Fn() -> BoxFuture<'static, Option<Vec<ProcessInfo>>> + Send + Sync>;

struct CachedSnapshot {
    at: Instant,
    processes: Option<Vec<ProcessInfo>>,
}

struct CachedSpecs {
    stamp: Option<(SystemTime, u64)>,
    specs: Vec<McpSpec>,
}

/// Minimum interval between repeated "failed to read process table" warnings so
/// a host without `/bin/ps` does not spam logs on every probe.
const ERROR_WARN_INTERVAL: Duration = Duration::from_secs(60);

/// Injectable OS process-start-token reader (`droppen_base::procs::start_token`
/// in production; overridable in tests to simulate PID reuse and unreadable
/// start times).
pub(super) type StartTokenReader = Arc<dyn Fn(u32) -> Option<String> + Send + Sync>;

/// Shared, concurrency-bounded process snapshot and MCP-config cache owned by
/// [`super::ClaudeCodeRuns`].
///
/// Serializes `/bin/ps` invocations through a `tokio::sync::Mutex` with a short
/// TTL so dozens of residents waking up simultaneously share a single snapshot,
/// and caches parsed `.claude.json` / `.mcp.json` files by `(mtime, len)` off
/// the async runtime via `spawn_blocking`.
pub(super) struct ProcessTableCache {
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
    pub(super) fn with_lister(lister: ProcessLister) -> Self {
        Self::with_lister_and_tokens(lister, Arc::new(droppen_base::procs::start_token))
    }

    /// Construct a cache with both a custom process lister and a custom start
    /// token reader (used by unit tests to verify triple-check PID-reuse guards).
    #[cfg(test)]
    pub(super) fn with_lister_and_tokens(lister: ProcessLister, start_tokens: StartTokenReader) -> Self {
        Self {
            lister,
            start_tokens,
            snapshot: tokio::sync::Mutex::new(None),
            last_error_warn: Mutex::new(None),
            spec_cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    #[cfg(not(test))]
    fn with_lister_and_tokens(lister: ProcessLister, start_tokens: StartTokenReader) -> Self {
        Self {
            lister,
            start_tokens,
            snapshot: tokio::sync::Mutex::new(None),
            last_error_warn: Mutex::new(None),
            spec_cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Read the immutable kernel start token for `pid` (Linux `/proc/<pid>/stat`
    /// starttime ticks; macOS `PROC_PIDTBSDINFO` start timestamp).
    pub(super) fn start_token(&self, pid: u32) -> Option<String> {
        (self.start_tokens)(pid)
    }

    /// Return a recent process table snapshot, running at most one probe per
    /// TTL across all callers.
    pub(super) async fn snapshot(&self) -> Option<Vec<ProcessInfo>> {
        self.snapshot_inner(false).await
    }

    /// Return a fresh process table snapshot, bypassing `SNAPSHOT_TTL` so
    /// post-exit archive cleanup sees the true live OS state immediately.
    pub(super) async fn fresh_snapshot(&self) -> Option<Vec<ProcessInfo>> {
        self.snapshot_inner(true).await
    }

    async fn snapshot_inner(&self, force_fresh: bool) -> Option<Vec<ProcessInfo>> {
        let mut guard = self.snapshot.lock().await;
        if !force_fresh {
            if let Some(cached) = guard.as_ref() {
                let ttl = if cached.processes.is_some() {
                    SNAPSHOT_TTL
                } else {
                    ERROR_SNAPSHOT_TTL
                };
                if cached.at.elapsed() < ttl {
                    return cached.processes.clone();
                }
            }
        }
        let fresh = (self.lister)().await;
        if fresh.is_none() {
            let mut last = self.last_error_warn.lock().expect("last_error_warn poisoned");
            if last.is_none_or(|at| at.elapsed() >= ERROR_WARN_INTERVAL) {
                *last = Some(Instant::now());
                tracing::warn!("failed to read process table; treating resident as having active non-MCP children (rate-limited to 1/min)");
            }
        }
        *guard = Some(CachedSnapshot {
            at: Instant::now(),
            processes: fresh.clone(),
        });
        fresh
    }

    /// Load configured stdio MCP specs without blocking the async runtime,
    /// reusing cached parses whenever a file's `(mtime, len)` is unchanged.
    async fn load_configured_mcp_specs(
        &self,
        mcp_config_path: Option<PathBuf>,
        paths: Arc<Paths>,
        cwd: Option<PathBuf>,
    ) -> Vec<McpSpec> {
        let cache = self.spec_cache.clone();
        tokio::task::spawn_blocking(move || load_configured_mcp_specs_cached(&cache, mcp_config_path.as_deref(), &paths, cwd.as_deref()))
            .await
            .unwrap_or_default()
    }
}

/// One configured stdio MCP server command read from Claude / Droppen MCP
/// configuration files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct McpSpec {
    /// Executable path or name (e.g. `droppen-server`, `npx`, `node`, `docker`).
    command: String,
    /// Distinctive non-flag arguments after skipping generic subcommands and
    /// flag values (e.g. `["mcp-agents"]`, `["ghcr.io/github/github-mcp-server"]`).
    identifying_args: Vec<String>,
}

/// One live non-MCP child process captured during descendant probing.
///
/// The raw `command` and `start_token` are kept ONLY in memory for triple
/// `(pgid, start_token, command)` verification before signalling on archive
/// retirement; logs, audit records, and API responses must use
/// [`ChildProcess::safe_label`] (`pid + basename`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ChildProcess {
    /// OS process id.
    pub pid: u32,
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
    pub(super) fn safe_label(&self) -> String {
        child_label(self.pid, &self.command)
    }
}

/// Format a child process as `"pid <pid>: <basename>"` with ZERO arguments.
pub(super) fn child_label(pid: u32, command: &str) -> String {
    let argv0 = command.split_whitespace().next().unwrap_or("");
    let raw_name = basename(argv0).trim_start_matches('-').trim();
    let name = if raw_name.is_empty() { "unknown" } else { raw_name };
    let clipped: String = name.chars().take(64).collect();
    format!("pid {pid}: {clipped}")
}

/// Result of verifying and terminating recorded non-MCP child processes after
/// the resident Claude process exits on archive.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct ChildTerminationOutcome {
    /// Safe `"pid N: <basename>"` labels confirmed no longer running.
    pub terminated: Vec<String>,
    /// Safe `"pid N: <basename>"` labels still running (or unverified).
    pub surviving: Vec<String>,
}

/// How long archive cleanup waits after sending `SIGTERM` to verified
/// same-process-group children before reporting stubborn ones as surviving.
pub(super) const CHILD_TERM_GRACE: Duration = Duration::from_secs(2);

/// Poll interval while waiting for `SIGTERM`'d children to exit.
const CHILD_TERM_POLL: Duration = Duration::from_millis(50);

/// Verify each recorded child against a fresh process snapshot after Claude has
/// exited, send `SIGTERM` ONLY to entries that pass triple verification
/// (`pgid == claude_pid`, identical non-empty `start_token`, and identical
/// `command` — preventing PID-reuse mis-signalling), wait up to `grace` for
/// them to exit, and return exact `terminated` vs `surviving` lists using safe
/// `pid + basename` labels.
///
/// Any child that fails verification (detached pgid, missing/changed start
/// token, changed command, or unreadable process table) is NEVER signalled and
/// is reported honestly in `surviving`.
pub(super) async fn terminate_verified_children<F>(
    cache: &ProcessTableCache,
    claude_pid: u32,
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
        // Process table unreadable: never send signals blindly, and honestly
        // report recorded children as unverified/surviving.
        return ChildTerminationOutcome {
            terminated: Vec::new(),
            surviving: targets.iter().map(ChildProcess::safe_label).collect(),
        };
    };

    let (mut terminated, mut surviving, to_signal) =
        classify_children_for_sigterm(claude_pid, targets, &procs, |pid| cache.start_token(pid));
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
            // L4-1: a signalled process is confirmed `terminated` ONLY when its
            // PID is gone from `procs` OR a different non-empty `start_token`
            // proves the original process exited and its PID was reused. If the
            // same process is still alive (even if it mutated its command title
            // or called `setsid`), keep waiting and report it as `surviving`.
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

/// Pure core classifying recorded targets against a post-exit snapshot:
/// - `pid` absent from `procs` -> already exited -> `terminated`
/// - `pid` present AND triple `(pgid == claude_pid, start_token, command)`
///   matches -> `to_signal` (safe to send `SIGTERM`)
/// - `pid` present AND triple verification fails (detached pgid, missing or
///   different start token, or different command) -> NEVER signal; report in
///   `surviving` so verification failures are surfaced honestly.
fn classify_children_for_sigterm<'a, T>(
    claude_pid: u32,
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
            // Process is gone from the process table: confirmed exited.
            terminated.push(target.safe_label());
            continue;
        };
        let live_token = read_start_token(target.pid);
        if triple_matches(claude_pid, target, live, live_token.as_deref()) {
            to_signal.push(target);
        } else {
            // Verification failed (PID reused, start_token unreadable/changed,
            // detached pgid, or changed command): never signal, report honestly.
            surviving.push(target.safe_label());
        }
    }
    (terminated, surviving, to_signal)
}

fn triple_matches(claude_pid: u32, target: &ChildProcess, live: &ProcessInfo, live_token: Option<&str>) -> bool {
    let Some(expected_token) = target.start_token.as_deref().filter(|s| !s.is_empty()) else {
        return false;
    };
    let Some(actual_token) = live_token.filter(|s| !s.is_empty()) else {
        return false;
    };
    claude_pid > 1
        && target.pgid == claude_pid
        && live.pgid == claude_pid
        && actual_token == expected_token
        && live.command == target.command
}

/// List live non-MCP descendant processes (or process-group members) under
/// `cli_pid`, or `Err(())` when `cli_pid <= 1` or the process table cannot be
/// read.
pub(super) async fn list_non_mcp_descendants(
    cache: &ProcessTableCache,
    cli_pid: u32,
    mcp_config_path: Option<&Path>,
    paths: &Arc<Paths>,
    cwd: Option<&Path>,
) -> Result<Vec<ChildProcess>, ()> {
    if cli_pid <= 1 {
        tracing::warn!(cli_pid, "invalid cli_pid during descendant probe");
        return Err(());
    }
    let Some(processes) = cache.snapshot().await else {
        return Err(());
    };
    let configured = cache
        .load_configured_mcp_specs(
            mcp_config_path.map(Path::to_path_buf),
            paths.clone(),
            cwd.map(Path::to_path_buf),
        )
        .await;
    let mut children = non_mcp_descendants_in(cli_pid, &processes, &configured);
    for child in &mut children {
        child.start_token = cache.start_token(child.pid);
    }
    Ok(children)
}

/// Whether `cli_pid` currently owns any live descendant (or process-group
/// member) that is NOT an MCP server or part of an MCP server's subtree.
///
/// Fails closed: returns `true` when `cli_pid <= 1` or when reading the process
/// table fails or times out.
#[cfg(test)]
pub(super) async fn has_non_mcp_descendants(
    cache: &ProcessTableCache,
    cli_pid: u32,
    mcp_config_path: Option<&Path>,
    paths: &Arc<Paths>,
    cwd: Option<&Path>,
) -> bool {
    match list_non_mcp_descendants(cache, cli_pid, mcp_config_path, paths, cwd).await {
        Ok(list) => !list.is_empty(),
        Err(()) => true,
    }
}

/// Pure testable core of [`has_non_mcp_descendants`].
///
/// Fails closed when `cli_pid <= 1`.
#[cfg(test)]
pub(super) fn has_non_mcp_descendants_in(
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
fn non_mcp_descendants_in(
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
                pgid: proc.pgid,
                start_token: None,
                command: proc.command.clone(),
            });
        }
    }
    non_mcp.sort_by_key(|c| c.pid);
    non_mcp
}

fn load_configured_mcp_specs_cached(
    cache: &Mutex<HashMap<PathBuf, CachedSpecs>>,
    mcp_config_path: Option<&Path>,
    paths: &Paths,
    cwd: Option<&Path>,
) -> Vec<McpSpec> {
    let mut files: Vec<PathBuf> = Vec::new();
    if let Some(path) = mcp_config_path {
        files.push(path.to_path_buf());
    }
    files.push(paths.home.join(".claude.json"));
    let roots = crate::claude_roots::ClaudeRoots::of(paths);
    files.push(roots.dir(droppen_instance::paths::ClaudeRoot::Managed).join(".claude.json"));
    files.push(roots.dir(droppen_instance::paths::ClaudeRoot::Local).join(".claude.json"));
    if let Some(cwd) = cwd {
        files.push(cwd.join(".mcp.json"));
    }
    let mut specs = Vec::new();
    for file in files {
        let stamp = std::fs::metadata(&file)
            .ok()
            .and_then(|meta| meta.modified().ok().map(|m| (m, meta.len())));
        if let Some(cached) = cache
            .lock()
            .expect("mcp spec cache poisoned")
            .get(&file)
            .filter(|entry| entry.stamp == stamp)
        {
            specs.extend(cached.specs.iter().cloned());
            continue;
        }
        let parsed = match stamp {
            Some(_) => std::fs::read_to_string(&file)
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
        guard.insert(file, CachedSpecs { stamp, specs: parsed });
    }
    specs
}

fn collect_mcp_specs_from_json(value: &Value, out: &mut Vec<McpSpec>) {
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
pub(super) fn is_mcp_process(command: &str, configured: &[McpSpec]) -> bool {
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
        let base = basename(&t);
        base == "mcp"
            || base.ends_with("-mcp")
            || base.ends_with("_mcp")
            || base.starts_with("mcp-")
            || base.starts_with("mcp_")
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
    // L-b: a configured shebang script (e.g. `"command": "/Users/x/bin/server.py"`)
    // appears in `ps` as `python3 /Users/x/bin/server.py`. When `argv[0]` is a
    // script interpreter, also check the first non-flag script argument against
    // `spec.command`.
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
        // Avoid matching bare generic interpreters/launchers (`node`, `python`,
        // `sh`, `docker`, `uv`) with no identifying argument against arbitrary
        // background scripts.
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
            proc(100, 99, 100, "claude --resume s1"),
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
        // Direct non-MCP child (`sleep 60`) blocks.
        let with_sleep = vec![
            proc(100, 99, 100, "claude --resume s1"),
            proc(101, 100, 100, "droppen-server mcp-agents"),
            proc(102, 100, 100, "sleep 60"),
        ];
        assert!(has_non_mcp_descendants_in(100, &with_sleep, &[]));

        // Background shell mentioning "mcp" in its command body still blocks.
        let with_shell_mentioning_mcp = vec![
            proc(100, 99, 100, "claude --resume s1"),
            proc(102, 100, 100, "/bin/sh -c sleep 60 && echo mcp"),
        ];
        assert!(has_non_mcp_descendants_in(100, &with_shell_mentioning_mcp, &[]));

        // Reparented grandchild (ppid=1) still in claude's process group (pgid=100) blocks.
        let with_reparented = vec![
            proc(100, 99, 100, "claude --resume s1"),
            proc(101, 100, 100, "droppen-server mcp-agents"),
            proc(105, 1, 100, "tail -f /tmp/build.log"),
        ];
        assert!(has_non_mcp_descendants_in(100, &with_reparented, &[]));
    }

    #[test]
    fn unrelated_processes_in_other_groups_are_ignored() {
        let procs = vec![
            proc(100, 99, 100, "claude --resume s1"),
            proc(200, 1, 200, "sleep 3600"),
        ];
        assert!(!has_non_mcp_descendants_in(100, &procs, &[]));
    }

    #[test]
    fn l2_configured_docker_and_short_bins_do_not_match_unrelated_background_commands() {
        let mut specs = Vec::new();
        collect_mcp_specs_from_json(
            &json!({
                "mcpServers": {
                    "gh": {
                        "command": "docker",
                        "args": ["run", "-i", "--rm", "-e", "TOKEN=1", "ghcr.io/example/gh-mcp-server"]
                    },
                    "uvtool": {
                        "command": "uv",
                        "args": ["run", "my-bridge-server"]
                    },
                    "shell_mcp": {
                        "command": "/bin/sh",
                        "args": ["-c", "/opt/my-custom-mcp.sh"]
                    }
                }
            }),
            &mut specs,
        );

        // Real configured MCPs match.
        assert!(is_mcp_process("docker run -i --rm ghcr.io/example/gh-mcp-server", &specs));
        assert!(is_mcp_process("uv run my-bridge-server", &specs));
        assert!(is_mcp_process("/bin/sh -c /opt/my-custom-mcp.sh", &specs));

        // Background shell running `docker run` must NOT be mistaken for MCP!
        assert!(!is_mcp_process("/bin/zsh -c docker run --rm alpine sleep 60", &specs));
        // Direct `docker run` of a different image must NOT match!
        assert!(!is_mcp_process("docker run --rm postgres:16", &specs));
        // Unrelated binary whose URL/args contain `uv` and `run` must NOT match!
        assert!(!is_mcp_process("curl https://example.com/uv/run/my-bridge-server", &specs));
        // Arbitrary shell command must NOT match shell MCP spec!
        assert!(!is_mcp_process("/bin/sh -c sleep 60", &specs));
    }

    #[tokio::test]
    async fn h1_process_list_failure_and_invalid_pid_fail_closed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Arc::new(Paths::new(dir.path().to_path_buf()));
        let failing = ProcessTableCache::with_lister(Arc::new(|| Box::pin(async { None })));
        let empty = ProcessTableCache::with_lister(Arc::new(|| Box::pin(async { Some(Vec::new()) })));

        assert!(
            has_non_mcp_descendants(&failing, 12345, None, &paths, None).await,
            "ps failure/timeout must fail closed (treat as having non-MCP children)"
        );
        assert!(
            has_non_mcp_descendants(&empty, 0, None, &paths, None).await,
            "cli_pid == 0 must fail closed"
        );
        assert!(
            has_non_mcp_descendants(&empty, 1, None, &paths, None).await,
            "cli_pid == 1 must fail closed"
        );
        assert!(has_non_mcp_descendants_in(0, &[], &[]));
        assert!(has_non_mcp_descendants_in(1, &[], &[]));
    }

    #[test]
    fn lb_shebang_script_mcp_spec_matches_interpreter_invocation_in_ps() {
        let mut specs = Vec::new();
        collect_mcp_specs_from_json(
            &json!({
                "mcpServers": {
                    "py_script": {
                        "command": "/Users/ada/bin/server.py",
                        "args": ["--stdio"]
                    },
                    "node_script": {
                        "command": "/opt/tools/bridge.mjs",
                        "args": []
                    }
                }
            }),
            &mut specs,
        );
        assert!(
            is_mcp_process("python3 /Users/ada/bin/server.py --stdio", &specs),
            "L-b: python3 running a configured shebang script must be recognised as MCP"
        );
        assert!(
            is_mcp_process("python3 -u /Users/ada/bin/server.py --stdio", &specs),
            "L-b: interpreter flags before the script path must be skipped"
        );
        assert!(
            is_mcp_process("node /opt/tools/bridge.mjs", &specs),
            "L-b: node running a configured script must be recognised as MCP"
        );
        assert!(
            !is_mcp_process("python3 /tmp/user_background_job.py", &specs),
            "L-b: unrelated python script must NOT match"
        );
        assert!(
            !is_mcp_process("python3 /Users/ada/bin/other.py --stdio", &specs),
            "L-b: different script path must NOT match"
        );
    }

    #[test]
    fn n4_child_label_strips_all_arguments_and_secrets() {
        let curl = child_label(
            1234,
            "/usr/bin/curl -H \"Authorization: Bearer ghp_secret123456\" https://alice:hunter2@db.example/api",
        );
        assert_eq!(curl, "pid 1234: curl");
        assert!(!curl.contains("ghp_secret123456"));
        assert!(!curl.contains("hunter2"));
        assert!(!curl.contains("Bearer"));

        let psql = child_label(5678, "psql postgres://admin:s3cr3t@10.0.0.5/prod");
        assert_eq!(psql, "pid 5678: psql");
        assert!(!psql.contains("s3cr3t"));

        let mysql = child_label(9012, "mysql -pTopSecret --password=also_secret");
        assert_eq!(mysql, "pid 9012: mysql");
        assert!(!mysql.contains("TopSecret"));
        assert!(!mysql.contains("also_secret"));

        assert_eq!(child_label(42, "-bash -c 'export TOKEN=xyz'"), "pid 42: bash");
        assert_eq!(child_label(43, ""), "pid 43: unknown");
    }

    #[tokio::test]
    async fn n5_terminate_verified_children_checks_pgid_start_token_and_command() {
        let claude_pid = 1000;
        let targets = vec![
            // 1000-exited: already gone before post-exit snapshot -> terminated, zero signal.
            ChildProcess {
                pid: 1000_1,
                pgid: claude_pid,
                start_token: Some("tok-gone".into()),
                command: "echo done".into(),
            },
            // 1001: triple matches (pgid == claude_pid, start_token, command) -> SIGTERM + exits -> terminated.
            ChildProcess {
                pid: 1001,
                pgid: claude_pid,
                start_token: Some("tok-1001".into()),
                command: "sleep 60".into(),
            },
            // 1002: PID reused with DIFFERENT start_token even though pgid and command match!
            // -> MUST NOT receive SIGTERM; reported honestly in surviving (verification failed).
            ChildProcess {
                pid: 1002,
                pgid: claude_pid,
                start_token: Some("tok-1002-old".into()),
                command: "npm run dev".into(),
            },
            // 1003: PID reused with different command -> MUST NOT receive SIGTERM; reported in surviving.
            ChildProcess {
                pid: 1003,
                pgid: claude_pid,
                start_token: Some("tok-1003".into()),
                command: "tail -f app.log".into(),
            },
            // 1004: detached child (pgid != claude_pid) -> MUST NOT receive SIGTERM; reported in surviving.
            ChildProcess {
                pid: 1004,
                pgid: 1004,
                start_token: Some("tok-1004".into()),
                command: "nohup server".into(),
            },
            // 1005: stubborn child matching triple that ignores SIGTERM -> signalled once, reported in surviving.
            ChildProcess {
                pid: 1005,
                pgid: claude_pid,
                start_token: Some("tok-1005".into()),
                command: "stubborn-worker --token=secret".into(),
            },
            // 1006: unreadable start_token (None) -> verification fails -> MUST NOT receive SIGTERM; reported in surviving.
            ChildProcess {
                pid: 1006,
                pgid: claude_pid,
                start_token: Some("tok-1006".into()),
                command: "mystery-job".into(),
            },
            // 1007 (L4-1): matches triple initially, receives SIGTERM, then mutates its
            // command title (e.g. setproctitle/exec) while STILL ALIVE with the SAME
            // start_token -> MUST stay in surviving, NEVER falsely reported terminated!
            ChildProcess {
                pid: 1007,
                pgid: claude_pid,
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
                        // 1002: same pgid + same command, DIFFERENT start_token (PID reused!)
                        proc(1002, 1, claude_pid, "npm run dev"),
                        // 1003: different command
                        proc(1003, 1, claude_pid, "unrelated-daemon"),
                        // 1004: detached pgid
                        proc(1004, 1, 1004, "nohup server"),
                        // 1005: ignores SIGTERM and stays alive across snapshots
                        proc(1005, 1, claude_pid, "stubborn-worker --token=secret"),
                        // 1006: alive, but start_token reader returns None
                        proc(1006, 1, claude_pid, "mystery-job"),
                        // 1007: initial snapshot matches; post-SIGTERM snapshots show mutated title/pgid
                        proc(
                            1007,
                            1,
                            if n == 0 { claude_pid } else { 1007 },
                            if n == 0 { "node dev-server.js" } else { "node shutting-down" },
                        ),
                    ];
                    if n == 0 {
                        // 1001 is alive on the initial post-exit snapshot, then gone after SIGTERM.
                        list.push(proc(1001, 1, claude_pid, "sleep 60"));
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
            claude_pid,
            &targets,
            Duration::from_millis(120),
            |pid| signalled.push(pid),
        )
        .await;

        assert_eq!(
            signalled,
            vec![1001, 1005, 1007],
            "SIGTERM must ONLY be sent when ALL THREE (pgid == claude_pid, start_token, command) match"
        );
        assert_eq!(
            outcome.terminated,
            vec!["pid 10001: echo", "pid 1001: sleep"]
        );
        assert_eq!(
            outcome.surviving,
            vec![
                "pid 1002: npm",
                "pid 1003: tail",
                "pid 1004: nohup",
                "pid 1006: mystery-job",
                "pid 1005: stubborn-worker",
                "pid 1007: node",
            ],
            "L4-1: verification failures, stubborn survivors, and still-alive title-mutated processes must all be reported in surviving"
        );
        // N4: neither list ever leaks arguments/secrets.
        for entry in outcome.terminated.iter().chain(outcome.surviving.iter()) {
            assert!(!entry.contains("secret"), "secret leaked in {entry}");
            assert!(!entry.contains("--token"), "args leaked in {entry}");
        }

        // Unreadable process table -> ZERO signals sent, all reported surviving.
        let failing = ProcessTableCache::with_lister(Arc::new(|| Box::pin(async { None })));
        let mut signalled_on_err = Vec::new();
        let err_outcome = terminate_verified_children(
            &failing,
            claude_pid,
            &targets[1..2],
            Duration::from_millis(20),
            |pid| signalled_on_err.push(pid),
        )
        .await;
        assert!(signalled_on_err.is_empty());
        assert!(err_outcome.terminated.is_empty());
        assert_eq!(err_outcome.surviving, vec!["pid 1001: sleep"]);
    }
}
