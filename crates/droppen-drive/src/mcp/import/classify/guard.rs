//! Self-loop detection and raw server-name helpers for MCP import:
//! [`entry_is_self_loop`] recognizes an entry that runs Droppen's own MCP
//! command or points at an MCP proxy on loopback, [`is_reserved_raw_name`]
//! recognizes a reserved name, [`suggest_id`] turns a raw name into a slug id,
//! and [`clip_raw_name`] shortens a long raw name for display.

use std::path::Path;

use serde_json::{Map, Value};

use crate::mcp::import::MAX_IMPORT_RAW_NAME;
use crate::mcp::is_loopback_url;
use crate::mcp::store::{MAX_SERVER_ID, RESERVED_SERVER_ID};

pub(super) fn entry_is_self_loop(obj: &Map<String, Value>) -> bool {
    if let Some(url) = obj.get("url").and_then(Value::as_str) {
        if is_loopback_proxy_url(url) {
            return true;
        }
    }
    if let Some(cmd) = obj.get("command").and_then(Value::as_str) {
        let args: Vec<String> = obj
            .get("args")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        if is_self_mcp_loop(cmd, &args) {
            return true;
        }
    }
    false
}

pub(in crate::mcp::import) fn is_reserved_raw_name(raw_name: &str) -> bool {
    let lower = raw_name.trim().to_ascii_lowercase();
    lower == RESERVED_SERVER_ID || lower == "droppen_agents"
}

fn command_stem(cmd: &str) -> String {
    let trimmed = cmd.trim();
    let file_name = Path::new(trimmed).file_name().and_then(|s| s.to_str()).unwrap_or(trimmed);
    let stem = file_name
        .strip_suffix(".exe")
        .or_else(|| file_name.strip_suffix(".EXE"))
        .unwrap_or(file_name);
    stem.to_ascii_lowercase()
}

/// Unwrap leading `env` / `/usr/bin/env` wrappers (including `KEY=VAL`, `-S`,
/// `-u`, `-C`, `-i`, `--`) to recover the underlying executable and its args.
fn unwrap_env_command(command: &str, args: &[String]) -> Option<(String, Vec<String>)> {
    let mut cmd = command.trim().to_string();
    let mut rest = args.to_vec();
    for _ in 0..8 {
        if command_stem(&cmd) != "env" {
            return Some((cmd, rest));
        }
        let mut idx = 0;
        let mut stop_flags = false;
        let mut split_expansions = 0;
        let mut next_cmd: Option<String> = None;
        let mut tail: Vec<String> = Vec::new();
        while idx < rest.len() {
            let tok = rest[idx].trim();
            if !stop_flags {
                if tok == "--" {
                    stop_flags = true;
                    idx += 1;
                    continue;
                }
                if tok == "-S" || tok == "--split-string" {
                    if split_expansions >= 8 {
                        return None;
                    }
                    let split_val = rest.get(idx + 1)?;
                    split_expansions += 1;
                    let mut expanded: Vec<String> = split_val.split_whitespace().map(str::to_string).collect();
                    expanded.extend_from_slice(&rest[idx + 2..]);
                    rest = expanded;
                    idx = 0;
                    continue;
                }
                if let Some(split_val) = tok.strip_prefix("--split-string=").or_else(|| tok.strip_prefix("-S")) {
                    if !split_val.is_empty() {
                        if split_expansions >= 8 {
                            return None;
                        }
                        split_expansions += 1;
                        let mut expanded: Vec<String> = split_val.split_whitespace().map(str::to_string).collect();
                        expanded.extend_from_slice(&rest[idx + 1..]);
                        rest = expanded;
                        idx = 0;
                        continue;
                    }
                }
                if matches!(tok, "-u" | "--unset" | "-C" | "--chdir") {
                    idx += 2;
                    continue;
                }
                if tok.starts_with('-') && tok != "-" {
                    idx += 1;
                    continue;
                }
            }
            if let Some((k, _)) = tok.split_once('=') {
                if !k.is_empty() {
                    idx += 1;
                    continue;
                }
            }
            next_cmd = Some(tok.to_string());
            tail = rest[idx + 1..].to_vec();
            break;
        }
        let unwrapped = next_cmd?;
        cmd = unwrapped;
        rest = tail;
    }
    Some((cmd, rest))
}

fn is_self_binary(cmd: &str) -> bool {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return false;
    }
    if matches!(
        command_stem(trimmed).as_str(),
        "droppen" | "droppen-server" | "remote-hand" | "remote-hand-server"
    ) {
        return true;
    }
    if let Ok(exe) = std::env::current_exe() {
        let cmd_path = Path::new(trimmed);
        if cmd_path == exe {
            return true;
        }
        if let (Ok(canon_cmd), Ok(canon_exe)) = (std::fs::canonicalize(cmd_path), std::fs::canonicalize(&exe)) {
            if canon_cmd == canon_exe {
                return true;
            }
        }
    }
    false
}

fn is_self_mcp_loop(command: &str, args: &[String]) -> bool {
    let Some((effective_cmd, effective_args)) = unwrap_env_command(command, args) else {
        return false;
    };
    if !effective_args.iter().any(|arg| matches!(arg.trim(), "mcp-agents" | "mcp-bridge")) {
        return false;
    }
    is_self_binary(&effective_cmd)
}

fn is_loopback_proxy_url(url: &str) -> bool {
    let trimmed = url.trim();
    if !is_loopback_url(trimmed) {
        return false;
    }
    let Ok(parsed) = reqwest::Url::parse(trimmed) else {
        return false;
    };
    let path = parsed.path();
    path == "/api/mcp-proxy" || path.starts_with("/api/mcp-proxy/")
}

/// Normalize an arbitrary Claude Code server name into a valid Droppen slug id.
pub(in crate::mcp::import) fn suggest_id(raw_name: &str) -> String {
    let mut out = String::with_capacity(raw_name.len().min(MAX_SERVER_ID));
    let mut prev_dash = true;
    for ch in raw_name.chars() {
        if ch.is_ascii_alphanumeric() {
            if out.len() >= MAX_SERVER_ID {
                break;
            }
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && out.len() < MAX_SERVER_ID {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

pub(super) fn clip_raw_name(raw_name: &str) -> String {
    if raw_name.len() <= MAX_IMPORT_RAW_NAME {
        return raw_name.to_string();
    }
    let mut end = MAX_IMPORT_RAW_NAME;
    while end > 0 && !raw_name.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\u{2026}", &raw_name[..end])
}
