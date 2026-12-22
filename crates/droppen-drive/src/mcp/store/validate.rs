//! Checks on what a client sends for an MCP server: id, headers, command, arguments, env and agents.

use std::collections::HashSet;

use gotcha::axum::http::header::{HeaderName, HeaderValue};

use droppen_base::env_block::{parse_env_block, EnvVar};
use droppen_base::process_env::{
    AGENTS_CONFIG_ENV, AGENTS_SCHEDULES_ENV, AGENTS_TOKEN_ENV, AGENTS_URL_ENV, DESKTOP_APP_ENV, MCP_CONFIG_ENV, MCP_SERVER_ENV, MCP_TOKEN_ENV,
    MCP_URL_ENV, NOTIFY_TOKEN_ENV, NOTIFY_URL_ENV, SHELL_READ_ENV,
};

use crate::credential_settings::valid_slug;

use super::types::{HttpHeader, McpHeaderInput};
use super::{MAX_AGENTS_FILTER, MAX_ARG, MAX_ARGS, MAX_COMMAND, MAX_HEADERS, MAX_HEADER_VALUE, MAX_SERVER_ID, RESERVED_SERVER_ID};

/// HTTP headers controlled by transport/protocol framing or Droppen's bridge,
/// refused in user-configured `headers` (matched case-insensitively).
pub(in crate::mcp) const DENIED_HEADERS: &[&str] = &[
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "upgrade",
    "proxy-connection",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "accept",
    "content-type",
    "mcp-session-id",
    "mcp-protocol-version",
    "x-rh-agent",
    "x-rh-agent-device",
    "x-rh-plugin",
];

/// Droppen server-only environment variable names refused in stdio MCP `env`.
pub(in crate::mcp) const DENIED_MCP_ENV_KEYS: &[&str] = &[
    DESKTOP_APP_ENV,
    SHELL_READ_ENV,
    NOTIFY_URL_ENV,
    NOTIFY_TOKEN_ENV,
    AGENTS_URL_ENV,
    AGENTS_TOKEN_ENV,
    AGENTS_CONFIG_ENV,
    AGENTS_SCHEDULES_ENV,
    MCP_URL_ENV,
    MCP_TOKEN_ENV,
    MCP_CONFIG_ENV,
    MCP_SERVER_ENV,
    droppen_base::program::RUN_AS_ENV,
];

/// Validate an MCP server id (valid slug and not [`RESERVED_SERVER_ID`]).
pub fn validate_server_id(id: &str) -> Result<(), String> {
    if !valid_slug(id, MAX_SERVER_ID) {
        return Err(format!(
            "an MCP server id must be 1-{MAX_SERVER_ID} lowercase letters, digits and dashes, starting with a letter or digit"
        ));
    }
    if id == RESERVED_SERVER_ID {
        return Err(format!("\"{RESERVED_SERVER_ID}\" is reserved for Droppen's built-in agent bus"));
    }
    Ok(())
}

/// Validate a list of HTTP header inputs without ever quoting rejected values.
pub fn validate_headers(inputs: &[McpHeaderInput]) -> Result<Vec<HttpHeader>, String> {
    if inputs.len() > MAX_HEADERS {
        return Err(format!("at most {MAX_HEADERS} HTTP headers can be configured per MCP server"));
    }
    let mut seen = HashSet::with_capacity(inputs.len());
    let mut out = Vec::with_capacity(inputs.len());
    for (index, input) in inputs.iter().enumerate() {
        let number = index + 1;
        let name = input.name.trim();
        if name.is_empty() || name.contains(['\r', '\n', '\0']) {
            return Err(format!("header #{number} must have a valid HTTP header name"));
        }
        let parsed_name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| format!("header #{number} is not a valid HTTP header name"))?;
        let lower = parsed_name.as_str().to_string();
        if DENIED_HEADERS.contains(&lower.as_str()) {
            return Err(format!(
                "header \"{name}\" is managed by Droppen or HTTP framing and cannot be overridden"
            ));
        }
        if !seen.insert(lower) {
            return Err(format!("header \"{name}\" is configured more than once"));
        }
        let value = input.value.trim();
        if value.len() > MAX_HEADER_VALUE {
            return Err(format!("header \"{name}\" value exceeds {MAX_HEADER_VALUE} bytes"));
        }
        if value.contains(['\r', '\n', '\0']) || HeaderValue::from_str(value).is_err() {
            return Err(format!("header \"{name}\" contains invalid characters"));
        }
        out.push(HttpHeader {
            name: name.to_string(),
            value: value.to_string(),
        });
    }
    Ok(out)
}

/// Validate a stdio executable command (absolute path or bare command name).
pub(in crate::mcp) fn validate_command(raw: &str) -> Result<String, String> {
    let command = raw.trim();
    if command.is_empty() {
        return Err("a stdio MCP server requires an executable command".into());
    }
    if command.len() > MAX_COMMAND || command.contains(['\n', '\r', '\0']) {
        return Err("the MCP server executable must be a single path or command name".into());
    }
    if command.contains('/') && !command.starts_with('/') {
        return Err("the MCP server executable must be an absolute path, or a command name to look up on PATH".into());
    }
    Ok(command.to_string())
}

/// Validate stdio command arguments.
pub(in crate::mcp) fn validate_args(args: &[String]) -> Result<Vec<String>, String> {
    if args.len() > MAX_ARGS || args.iter().any(|arg| arg.len() > MAX_ARG || arg.contains(['\n', '\r', '\0'])) {
        return Err(format!("MCP server arguments must be at most {MAX_ARGS} single-line words"));
    }
    Ok(args.to_vec())
}

/// Parse a `KEY=VALUE` environment block for a stdio MCP server; an empty or
/// comment-only block clears the variables.
pub(in crate::mcp) fn parse_env(block: &str) -> Result<Vec<EnvVar>, String> {
    let empty = block
        .trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .all(|line| line.is_empty() || line.starts_with('#'));
    if empty {
        return Ok(Vec::new());
    }
    let vars = parse_env_block(block).map_err(|error| error.to_string())?;
    for var in &vars {
        if DENIED_MCP_ENV_KEYS.contains(&var.key.as_str()) {
            return Err(format!("{} is reserved by Droppen and cannot be set on an MCP server", var.key));
        }
    }
    Ok(vars)
}

/// Validate and deduplicate an `agents` filter list.
pub(in crate::mcp) fn validate_agents(agents: &[String]) -> Result<Vec<String>, String> {
    if agents.len() > MAX_AGENTS_FILTER {
        return Err(format!("at most {MAX_AGENTS_FILTER} agent ids can be listed"));
    }
    let mut seen = HashSet::with_capacity(agents.len());
    let mut out = Vec::with_capacity(agents.len());
    for raw in agents {
        let id = raw.trim();
        if !valid_slug(id, MAX_SERVER_ID) {
            return Err(format!(
                "every agent id must be 1-{MAX_SERVER_ID} lowercase letters, digits and dashes, starting with a letter or digit"
            ));
        }
        if seen.insert(id.to_string()) {
            out.push(id.to_string());
        }
    }
    Ok(out)
}
