//! Private (`0600`) credential-file loading for `droppen mcp-bridge`.
//!
//! Used when an agent CLI receives `DROPPEN_MCP_CONFIG` (path to an
//! instance-private `0600` JSON file such as `codex-<shim>.json`) and
//! `DROPPEN_MCP_SERVER` (the server slug key inside `"servers"`) instead of
//! inline `DROPPEN_MCP_URL` / `DROPPEN_MCP_TOKEN` variables. That keeps
//! scoped `rhm1` tokens out of the CLI's argv and process environment, and
//! allows atomic rebinding (for example, Codex `thread/start` swapping a
//! temporary startup lease for the canonical thread lease before `turn/start`).

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use droppen_base::process_env::{MCP_CONFIG_ENV, MCP_SERVER_ENV};

use super::{validate_loopback_proxy_url, validate_token};

/// Maximum bytes accepted from a `DROPPEN_MCP_CONFIG` JSON file (256 KiB).
pub(super) const MAX_CONFIG_BYTES: u64 = 256 * 1024;

/// Where a bridge obtained its loopback proxy URL and token, and whether it
/// can reload a rebound token from disk on `401 mcp_proxy_token_revoked`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum CredentialSource {
    /// Inline `DROPPEN_MCP_URL` + `DROPPEN_MCP_TOKEN` environment variables.
    Env,
    /// Private (`0600`) JSON file (`DROPPEN_MCP_CONFIG`) keyed by server slug
    /// (`DROPPEN_MCP_SERVER`).
    File { path: PathBuf, server: String },
}

#[derive(Debug, Deserialize)]
struct BridgeConfigFile {
    #[serde(default)]
    servers: HashMap<String, ServerEntry>,
}

#[derive(Debug, Deserialize)]
struct ServerEntry {
    url: String,
    token: String,
}

/// Resolve `DROPPEN_MCP_CONFIG` + `DROPPEN_MCP_SERVER` from `lookup`, if
/// `DROPPEN_MCP_CONFIG` is set and non-empty. Returns `Ok(None)` when file
/// mode is not configured so the caller falls back to inline env vars.
pub(super) fn lookup_file_source(lookup: &impl Fn(&str) -> Option<String>) -> Result<Option<(PathBuf, String)>, String> {
    let Some(path) = lookup(MCP_CONFIG_ENV)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };
    let server = lookup(MCP_SERVER_ENV)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("{MCP_SERVER_ENV} is not set"))?;
    if server.contains('/') || server.bytes().any(|b| b.is_ascii_control()) {
        return Err(format!("{MCP_SERVER_ENV} must name a single MCP server id"));
    }
    Ok(Some((PathBuf::from(path), server)))
}

/// Load and validate `(url, token, server_name)` for `server` from a private
/// (`0600`) `DROPPEN_MCP_CONFIG` JSON file.
pub(super) fn load_from_file(path: &Path, server: &str) -> Result<(String, String, String), String> {
    let file = std::fs::File::open(path).map_err(|error| format!("cannot open MCP config file: {error}"))?;
    droppen_base::fsutil::check_private_file(&file)
        .map_err(|reason| format!("MCP config file rejected: {reason}"))?;
    let mut buf = Vec::new();
    file.take(MAX_CONFIG_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|error| format!("cannot read MCP config file: {error}"))?;
    if buf.len() as u64 > MAX_CONFIG_BYTES {
        return Err(format!("MCP config file exceeds {MAX_CONFIG_BYTES} byte limit"));
    }
    let raw = String::from_utf8(buf).map_err(|_| "MCP config file is not valid UTF-8".to_string())?;
    let parsed: BridgeConfigFile =
        serde_json::from_str(&raw).map_err(|error| format!("invalid MCP config file: {error}"))?;
    let entry = parsed
        .servers
        .get(server)
        .ok_or_else(|| format!("MCP server \"{server}\" not found in config file"))?;
    let url = entry.url.trim().to_string();
    let token = entry.token.trim().to_string();
    let url_server = validate_loopback_proxy_url(&url)?;
    if !server_matches_url_target(server, &url_server) {
        return Err(format!(
            "MCP config file URL target \"{url_server}\" does not match {MCP_SERVER_ENV} \"{server}\""
        ));
    }
    validate_token(&token)?;
    Ok((url, token, url_server))
}

/// Whether `DROPPEN_MCP_SERVER` (`server`) matches the proxy URL's canonical
/// server slug (`url_server`) either directly or via a deterministic Codex
/// collision-avoidance alias (`<id>-droppen` or `<id>-droppen-<n>`).
fn server_matches_url_target(server: &str, url_server: &str) -> bool {
    if server == url_server {
        return true;
    }
    let Some(suffix) = server.strip_prefix(url_server) else {
        return false;
    };
    if suffix == "-droppen" {
        return true;
    }
    let Some(rest) = suffix.strip_prefix("-droppen-") else {
        return false;
    };
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
}
