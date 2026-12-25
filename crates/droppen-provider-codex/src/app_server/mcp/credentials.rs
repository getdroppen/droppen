//! Reading and writing the per-app-server `0600` `codex-<shim>.json` MCP
//! credentials file.
//!
//! Written by the Codex app-server driver before spawn and after `thread/start`,
//! and read by `mcp-agents`, `mcp-bridge`, and post-restart lease rehydration.

use std::path::Path;

use serde::{Serialize, Serializer};
use serde_json::Value;

use droppen_base::process_env::{AGENTS_TOKEN_ENV, AGENTS_URL_ENV, MCP_TOKEN_ENV, MCP_URL_ENV};
use droppen_provider::StdioMcpServer;

/// Maximum bytes read from `codex-<shim>.json` when rehydrating leases after a
/// server restart (256 KiB).
const MAX_REHYDRATE_BYTES: u64 = 256 * 1024;

// No `Debug` derive on these serialization types: they carry capability tokens.

#[derive(Serialize)]
struct CodexMcpCredentials<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    token: Option<&'a str>,
    #[serde(skip_serializing_if = "Vec::is_empty", serialize_with = "serialize_ordered_servers")]
    servers: Vec<(&'a str, CodexMcpServer<'a>)>,
}

#[derive(Serialize)]
struct CodexMcpServer<'a> {
    url: &'a str,
    token: &'a str,
}

fn serialize_ordered_servers<S: Serializer>(servers: &[(&str, CodexMcpServer<'_>)], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_map(servers.iter().map(|(key, value)| (*key, value)))
}

#[cfg(test)]
pub(in super::super) fn write_codex_mcp_config(path: &Path, server: &StdioMcpServer) -> Result<(), String> {
    write_codex_mcp_file(path, Some(server), &[])
}

/// Atomically write the private (`0600`) `codex-<shim>.json` credentials file
/// carrying optional `droppen-agents` (`url`, `token`) and optional extra MCP
/// server entries keyed by `(mount_key, server)`.
pub(in super::super) fn write_codex_mcp_file_with_keys(
    path: &Path,
    agents: Option<&StdioMcpServer>,
    extra: &[(String, &StdioMcpServer)],
) -> Result<(), String> {
    let (url, token) = match agents {
        Some(server) => {
            let url = server
                .env
                .iter()
                .find(|(k, _)| k == AGENTS_URL_ENV)
                .map(|(_, v)| v.as_str())
                .ok_or_else(|| format!("missing {AGENTS_URL_ENV}"))?;
            let token = server
                .env
                .iter()
                .find(|(k, _)| k == AGENTS_TOKEN_ENV)
                .map(|(_, v)| v.as_str())
                .ok_or_else(|| format!("missing {AGENTS_TOKEN_ENV}"))?;
            (Some(url), Some(token))
        }
        None => (None, None),
    };
    let mut servers: Vec<(&str, CodexMcpServer<'_>)> = Vec::with_capacity(extra.len());
    for (mount_key, server) in extra {
        let Some(url) = server.env.iter().find(|(k, _)| k == MCP_URL_ENV).map(|(_, v)| v.as_str()) else {
            continue;
        };
        let Some(token) = server.env.iter().find(|(k, _)| k == MCP_TOKEN_ENV).map(|(_, v)| v.as_str()) else {
            continue;
        };
        let entry = CodexMcpServer { url, token };
        if let Some((_, slot)) = servers.iter_mut().find(|(existing, _)| *existing == mount_key.as_str()) {
            *slot = entry;
        } else {
            servers.push((mount_key.as_str(), entry));
        }
    }
    if url.is_none() && servers.is_empty() {
        return Err("no Codex MCP credentials to write".to_string());
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        droppen_base::fsutil::ensure_private_dir(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    }
    let credentials = CodexMcpCredentials { url, token, servers };
    let payload = serde_json::to_vec(&credentials).map_err(|error| error.to_string())?;
    droppen_base::fsutil::write_private_reporting_path(path, &payload)
}

/// Convenience wrapper for tests writing unaliased extra MCP server entries.
#[cfg(test)]
pub(in super::super) fn write_codex_mcp_file(path: &Path, agents: Option<&StdioMcpServer>, extra: &[StdioMcpServer]) -> Result<(), String> {
    let entries: Vec<(String, &StdioMcpServer)> = extra.iter().map(|s| (s.name.clone(), s)).collect();
    write_codex_mcp_file_with_keys(path, agents, &entries)
}

/// Extract extra MCP `rhm1` tokens from a private (`0600`) `codex-<shim>.json`
/// file for post-restart lease rehydration.
pub(in super::super) fn read_codex_mcp_tokens(path: &Path) -> Vec<String> {
    let Ok(buf) = droppen_base::fsutil::read_private_file_bounded(path, MAX_REHYDRATE_BYTES) else {
        return Vec::new();
    };
    let Ok(parsed) = serde_json::from_slice::<Value>(&buf) else {
        return Vec::new();
    };
    let Some(servers) = parsed.get("servers").and_then(Value::as_object) else {
        return Vec::new();
    };
    servers
        .values()
        .filter_map(|entry| {
            entry
                .get("token")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|token| !token.is_empty())
                .map(str::to_string)
        })
        .collect()
}
