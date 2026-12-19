//! Configured and heuristic stdio MCP server process matching.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::basename;
use crate::StdioMcpServer;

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

/// Async wrapper over [`collect_mcp_specs_from_codex_toml`] using `spawn_blocking`.
pub async fn collect_codex_toml_mcp_specs(path: PathBuf) -> Vec<McpSpec> {
    if !path.is_file() {
        return Vec::new();
    }
    tokio::task::spawn_blocking(move || collect_mcp_specs_from_codex_toml(&path))
        .await
        .unwrap_or_default()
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
