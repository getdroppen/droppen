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

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

use droppen_base::procs::ProcessInfo;
use droppen_instance::paths::Paths;
use serde_json::Value;

/// One configured stdio MCP server command read from Claude / Droppen MCP
/// configuration files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct McpSpec {
    /// Executable path or name (e.g. `droppen-server`, `npx`, `node`).
    command: String,
    /// Optional identifying non-flag argument (e.g. `mcp-agents`,
    /// `@example/mcp-server`, `/path/to/server.js`).
    identifying_arg: Option<String>,
}

/// Whether `cli_pid` currently owns any live descendant (or process-group
/// member) that is NOT an MCP server or part of an MCP server's subtree.
pub(super) async fn has_non_mcp_descendants(
    cli_pid: u32,
    mcp_config_path: Option<&Path>,
    paths: &Paths,
    cwd: Option<&Path>,
) -> bool {
    if cli_pid <= 1 {
        return false;
    }
    let Some(processes) = droppen_base::procs::list_processes().await else {
        return false;
    };
    let configured = load_configured_mcp_specs(mcp_config_path, paths, cwd);
    has_non_mcp_descendants_in(cli_pid, &processes, &configured)
}

/// Pure testable core of [`has_non_mcp_descendants`].
pub(super) fn has_non_mcp_descendants_in(
    cli_pid: u32,
    processes: &[ProcessInfo],
    configured: &[McpSpec],
) -> bool {
    if cli_pid <= 1 {
        return false;
    }
    let mut children_by_ppid: HashMap<u32, Vec<&ProcessInfo>> = HashMap::new();
    for proc in processes {
        children_by_ppid.entry(proc.ppid).or_default().push(proc);
    }

    let mut mcp_roots: VecDeque<u32> = VecDeque::new();
    if let Some(direct) = children_by_ppid.get(&cli_pid) {
        for child in direct {
            if is_mcp_process(&child.command, configured) {
                mcp_roots.push_back(child.pid);
            } else {
                return true;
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
        if !is_mcp_process(&proc.command, configured) {
            return true;
        }
    }
    false
}

/// Load configured stdio MCP server specs from Droppen's per-shim
/// `--mcp-config`, the Claude roots' `.claude.json`, and `<cwd>/.mcp.json`.
pub(super) fn load_configured_mcp_specs(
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
        let Ok(raw) = std::fs::read_to_string(&file) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        collect_mcp_specs_from_json(&value, &mut specs);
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
    let identifying_arg = server
        .get("args")
        .and_then(Value::as_array)
        .and_then(|args| {
            args.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .find(|arg| !arg.is_empty() && !arg.starts_with('-'))
                .map(str::to_owned)
        });
    out.push(McpSpec {
        command: command.to_string(),
        identifying_arg,
    });
}

/// Whether `command` looks like an MCP server process (either explicitly
/// configured or matching standard MCP server invocation patterns).
///
/// Interactive/subcommand shells (`sh -c ...`, `bash -c ...`, `zsh -c ...`) are
/// NEVER matched by the heuristic fallback so a background Bash command whose
/// body happens to contain the word "mcp" is still treated as non-MCP work.
pub(super) fn is_mcp_process(command: &str, configured: &[McpSpec]) -> bool {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return false;
    }
    // 1. Explicit match against configured stdio MCP servers.
    for spec in configured {
        if matches_spec(trimmed, spec) {
            return true;
        }
    }

    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    let Some(first) = tokens.first() else {
        return false;
    };
    let bin = basename(first).to_ascii_lowercase();

    // 2. Shell `-c` invocations belong to Bash/Monitor tools unless explicitly
    //    configured as an MCP server above.
    if is_shell_binary(&bin) && tokens.iter().skip(1).any(|t| *t == "-c" || *t == "-lc" || *t == "-ic") {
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

fn matches_spec(command: &str, spec: &McpSpec) -> bool {
    let spec_bin = basename(&spec.command);
    if spec_bin.is_empty() {
        return false;
    }
    let has_bin = command.contains(&spec.command)
        || command
            .split_whitespace()
            .next()
            .is_some_and(|first| basename(first) == spec_bin);
    if !has_bin {
        return false;
    }
    match &spec.identifying_arg {
        Some(arg) => command.contains(arg),
        // Avoid matching bare generic interpreters (`node`, `python`, `sh`) with
        // no identifying argument against arbitrary background scripts.
        None => !is_generic_runtime(spec_bin),
    }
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
            "node" | "python" | "python3" | "ruby" | "perl" | "npx" | "npm" | "pnpm" | "uvx" | "uv" | "bun" | "deno" | "env"
        )
}

#[cfg(test)]
mod tests {
    use super::*;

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
            identifying_arg: Some("custom_tool_bridge.py".into()),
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
}
