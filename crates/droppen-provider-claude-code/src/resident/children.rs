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

/// Shared, concurrency-bounded process snapshot and MCP-config cache owned by
/// [`super::ClaudeCodeRuns`].
///
/// Serializes `/bin/ps` invocations through a `tokio::sync::Mutex` with a short
/// TTL so dozens of residents waking up simultaneously share a single snapshot,
/// and caches parsed `.claude.json` / `.mcp.json` files by `(mtime, len)` off
/// the async runtime via `spawn_blocking`.
pub(super) struct ProcessTableCache {
    lister: ProcessLister,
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
        Self {
            lister,
            snapshot: tokio::sync::Mutex::new(None),
            last_error_warn: Mutex::new(None),
            spec_cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Return a recent process table snapshot, running at most one probe per
    /// TTL across all callers.
    pub(super) async fn snapshot(&self) -> Option<Vec<ProcessInfo>> {
        let mut guard = self.snapshot.lock().await;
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

/// List live non-MCP descendant processes (or process-group members) under
/// `cli_pid` as `(pid, command)` pairs, or `Err(())` when `cli_pid <= 1` or the
/// process table cannot be read.
pub(super) async fn list_non_mcp_descendants(
    cache: &ProcessTableCache,
    cli_pid: u32,
    mcp_config_path: Option<&Path>,
    paths: &Arc<Paths>,
    cwd: Option<&Path>,
) -> Result<Vec<(u32, String)>, ()> {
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
    Ok(non_mcp_descendants_in(cli_pid, &processes, &configured))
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
/// member under `cli_pid` as `(pid, command)`.
fn non_mcp_descendants_in(
    cli_pid: u32,
    processes: &[ProcessInfo],
    configured: &[McpSpec],
) -> Vec<(u32, String)> {
    let mut children_by_ppid: HashMap<u32, Vec<&ProcessInfo>> = HashMap::new();
    for proc in processes {
        children_by_ppid.entry(proc.ppid).or_default().push(proc);
    }

    let mut non_mcp: Vec<(u32, String)> = Vec::new();
    let mut seen_non_mcp: HashSet<u32> = HashSet::new();
    let mut mcp_roots: VecDeque<u32> = VecDeque::new();
    if let Some(direct) = children_by_ppid.get(&cli_pid) {
        for child in direct {
            if is_mcp_process(&child.command, configured) {
                mcp_roots.push_back(child.pid);
            } else if seen_non_mcp.insert(child.pid) {
                non_mcp.push((child.pid, child.command.clone()));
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
            non_mcp.push((proc.pid, proc.command.clone()));
        }
    }
    non_mcp.sort_by_key(|(pid, _)| *pid);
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
}
