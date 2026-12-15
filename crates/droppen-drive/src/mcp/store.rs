//! Persistent store and validation for instance-scoped extra MCP servers.
//!
//! Rows live in `Paths::instance_db()` (`mcp_servers` table). Writes are
//! serialized through a process-wide mutex around the read-modify-write cycle
//! and committed atomically through `droppen_instance::db`.

mod types;
mod url;
mod validate;

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::PathBuf;

use gotcha::axum::http::header::{HeaderName, HeaderValue};
use gotcha::Schematic;
use serde::{Deserialize, Serialize};

use droppen_base::env_block::{parse_env_block, EnvVar};
use droppen_base::process_env::{
    AGENTS_CONFIG_ENV, AGENTS_TOKEN_ENV, AGENTS_URL_ENV, DESKTOP_APP_ENV, MCP_CONFIG_ENV, MCP_SERVER_ENV,
    MCP_TOKEN_ENV, MCP_URL_ENV, NOTIFY_TOKEN_ENV, NOTIFY_URL_ENV, SHELL_READ_ENV,
};
use droppen_base::time::iso8601;
use droppen_http::openapi_ext::{double_option, Optional};
use droppen_instance::paths::Paths;

use crate::credential_settings::{deserialize_non_null_optional, valid_slug};

/// Built-in MCP server name reserved for Droppen's local agent bus.
pub const RESERVED_SERVER_ID: &str = "droppen-agents";
/// Maximum length of an MCP server slug id.
pub const MAX_SERVER_ID: usize = 64;
/// Maximum number of extra MCP servers configured per instance.
pub const MAX_SERVERS: usize = 32;
/// Maximum byte length of a server display name.
pub const MAX_NAME: usize = 64;
/// Maximum byte length of an HTTP endpoint URL.
pub const MAX_URL: usize = 2048;
/// Maximum number of custom HTTP headers per server.
pub const MAX_HEADERS: usize = 32;
/// Maximum byte length of one HTTP header value.
pub const MAX_HEADER_VALUE: usize = 8 * 1024;
/// Maximum byte length of a stdio command executable.
pub const MAX_COMMAND: usize = 4096;
/// Maximum number of arguments for a stdio server.
pub const MAX_ARGS: usize = 64;
/// Maximum byte length of a single stdio argument.
pub const MAX_ARG: usize = 4096;
/// Maximum number of agent ids in a server's `agents` filter.
pub const MAX_AGENTS_FILTER: usize = 64;
/// Default per-request timeout in seconds when `timeout_secs` is unset.
pub const DEFAULT_TIMEOUT_SECS: u32 = 30;
/// Minimum allowed per-request timeout in seconds.
pub const MIN_TIMEOUT_SECS: u32 = 1;
/// Maximum allowed per-request timeout in seconds.
pub const MAX_TIMEOUT_SECS: u32 = 300;
/// Maximum byte length kept in `McpServerCheck::error`.
pub const MAX_CHECK_ERROR: usize = 4096;
/// Maximum number of tool names retained in `McpServerCheck::tool_names`.
pub const MAX_CHECK_TOOLS: usize = 50;
/// Maximum character count for short strings reported by an upstream server.
pub const MAX_CHECK_WORD: usize = 256;

/// Serialize read-modify-write updates to `mcp_servers` within this process.
static WRITES: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Borrowed view of the fields that determine runtime connection/execution
/// behavior; used as the single source of truth for `lastCheck` invalidation
/// and concurrent `record_check` verification.
#[derive(PartialEq, Eq)]
pub(super) struct RuntimeConfig<'a> {
    transport: McpTransport,
    url: &'a str,
    headers: &'a [HttpHeader],
    command: &'a str,
    args: &'a [String],
    env: &'a [EnvVar],
    timeout_secs: Option<u32>,
}

/// Serialized row stored in `instance_db`'s `mcp_servers` table.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stored {
    #[serde(default)]
    name: String,
    #[serde(default = "default_enabled")]
    enabled: bool,
    transport: McpTransport,
    #[serde(default)]
    agents: Vec<String>,
    #[serde(default)]
    url: String,
    #[serde(default)]
    headers: Vec<HttpHeader>,
    #[serde(default)]
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: Vec<EnvVar>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    timeout_secs: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_check: Option<McpServerCheck>,
    #[serde(default)]
    generation: String,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
}

impl fmt::Debug for Stored {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let header_names: Vec<&str> = self.headers.iter().map(|h| h.name.as_str()).collect();
        let env_names: Vec<&str> = self.env.iter().map(|v| v.key.as_str()).collect();
        f.debug_struct("Stored")
            .field("name", &self.name)
            .field("enabled", &self.enabled)
            .field("transport", &self.transport)
            .field("agents", &self.agents)
            .field("url", &sanitize_url_for_log(&self.url))
            .field("header_names", &header_names)
            .field("command", &self.command)
            .field("args_count", &self.args.len())
            .field("env_names", &env_names)
            .field("timeout_secs", &self.timeout_secs)
            .finish_non_exhaustive()
    }
}

fn default_enabled() -> bool {
    true
}

impl Stored {
    fn into_server(self, id: &str) -> Option<McpServer> {
        match self.transport {
            McpTransport::Http if self.url.trim().is_empty() => return None,
            McpTransport::Stdio if self.command.trim().is_empty() => return None,
            _ => {}
        }
        let name = match self.name.trim() {
            "" => id.to_string(),
            trimmed => trimmed.to_string(),
        };
        Some(McpServer {
            id: id.to_string(),
            name,
            enabled: self.enabled,
            transport: self.transport,
            agents: self.agents,
            url: self.url,
            headers: self.headers,
            command: self.command,
            args: self.args,
            env: self.env,
            timeout_secs: self.timeout_secs,
            last_check: self.last_check,
            generation: self.generation,
            created_at: self.created_at,
            updated_at: self.updated_at,
        })
    }

    fn runtime_config(&self) -> RuntimeConfig<'_> {
        RuntimeConfig {
            transport: self.transport,
            url: &self.url,
            headers: &self.headers,
            command: &self.command,
            args: &self.args,
            env: &self.env,
            timeout_secs: self.timeout_secs,
        }
    }
}

/// A fresh row generation ([`McpServer::generation`]).
fn new_generation() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// Instance-scoped store over `Paths::instance_db()`.
#[derive(Debug, Clone)]
pub struct McpServerStore(PathBuf);

impl McpServerStore {
    /// Store for the instance named by `paths`.
    pub fn of(paths: &Paths) -> Self {
        Self(paths.instance_db())
    }

    /// Every configured extra MCP server for this instance, sorted by id.
    pub fn list(&self) -> Vec<McpServer> {
        droppen_instance::db::at(&self.0)
            .list_mcp_server_rows()
            .into_iter()
            .filter(|(id, _)| validate_server_id(id).is_ok())
            .filter_map(|(id, raw)| serde_json::from_str::<Stored>(&raw).ok()?.into_server(&id))
            .collect()
    }

    /// One configured extra MCP server by `id`, or `None`.
    pub fn get(&self, id: &str) -> Option<McpServer> {
        if validate_server_id(id).is_err() {
            return None;
        }
        let raw = droppen_instance::db::at(&self.0).get_mcp_server_row(id)?;
        serde_json::from_str::<Stored>(&raw).ok()?.into_server(id)
    }

    /// Create or patch the MCP server `id`. Returns `(saved, created)`.
    ///
    /// Refuses with [`StoreError::Conflict`] (`409`) if an existing row for
    /// `id` cannot be parsed by this binary version (forward-compatibility
    /// protection against overwriting rows written by a newer release).
    pub fn upsert(&self, id: &str, patch: &McpServerUpdate) -> Result<(McpServer, bool), StoreError> {
        validate_server_id(id).map_err(StoreError::Invalid)?;
        let _writing = WRITES.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let db = droppen_instance::db::at(&self.0);
        let rows = db
            .try_list_mcp_server_rows()
            .map_err(|error| StoreError::Internal(format!("cannot read MCP servers: {error}")))?;
        let existing = match rows.get(id) {
            Some(raw) => match serde_json::from_str::<Stored>(raw) {
                Ok(stored) => Some(stored),
                Err(_) => {
                    tracing::warn!(server_id = %id, "mcp: refusing to overwrite unparseable mcp_servers row");
                    return Err(StoreError::Conflict(format!(
                        "stored MCP server \"{id}\" uses an unrecognized format; refusing to overwrite"
                    )));
                }
            },
            None => None,
        };
        let created = existing.is_none();
        if created && rows.len() >= MAX_SERVERS {
            return Err(StoreError::Invalid(format!(
                "at most {MAX_SERVERS} extra MCP servers can be configured per instance"
            )));
        }

        let now = iso8601(std::time::SystemTime::now());
        let prev_snapshot = existing.clone();
        let mut next = match existing {
            Some(stored) => stored,
            None => {
                let Some(transport) = patch.transport.0 else {
                    return Err(StoreError::Invalid(
                        "transport (\"http\" or \"stdio\") is required when creating an MCP server".into(),
                    ));
                };
                Stored {
                    name: String::new(),
                    enabled: true,
                    transport,
                    agents: Vec::new(),
                    url: String::new(),
                    headers: Vec::new(),
                    command: String::new(),
                    args: Vec::new(),
                    env: Vec::new(),
                    timeout_secs: None,
                    last_check: None,
                    generation: new_generation(),
                    created_at: now.clone(),
                    updated_at: now.clone(),
                }
            }
        };

        if let Some(new_transport) = patch.transport.0 {
            if new_transport != next.transport {
                next.transport = new_transport;
                // Purge fields belonging to the previous transport so stale
                // credentials never linger in SQLite.
                match new_transport {
                    McpTransport::Http => {
                        next.command.clear();
                        next.args.clear();
                        next.env.clear();
                    }
                    McpTransport::Stdio => {
                        next.url.clear();
                        next.headers.clear();
                    }
                }
            }
        }

        // Reject fields that belong to the other transport.
        match next.transport {
            McpTransport::Http => {
                if patch.command.0.is_some() || patch.args.0.is_some() || patch.env.0.is_some() {
                    return Err(StoreError::Invalid(
                        "command, args, and env apply only to stdio MCP servers".into(),
                    ));
                }
            }
            McpTransport::Stdio => {
                if patch.url.0.is_some() || patch.headers.0.is_some() {
                    return Err(StoreError::Invalid(
                        "url and headers apply only to http MCP servers".into(),
                    ));
                }
            }
        }

        if let Some(name) = patch.name.as_deref() {
            let name = name.trim();
            if name.len() > MAX_NAME || name.chars().any(char::is_control) {
                return Err(StoreError::Invalid(format!(
                    "the MCP server name must be a single line of at most {MAX_NAME} bytes"
                )));
            }
            next.name = name.to_string();
        }
        if let Some(enabled) = patch.enabled.0 {
            next.enabled = enabled;
        }
        if let Some(agents) = patch.agents.0.as_deref() {
            next.agents = validate_agents(agents).map_err(StoreError::Invalid)?;
        }
        if let Some(timeout) = patch.timeout_secs {
            if let Some(secs) = timeout {
                if !(MIN_TIMEOUT_SECS..=MAX_TIMEOUT_SECS).contains(&secs) {
                    return Err(StoreError::Invalid(format!(
                        "timeoutSecs must be between {MIN_TIMEOUT_SECS} and {MAX_TIMEOUT_SECS}"
                    )));
                }
            }
            next.timeout_secs = timeout;
        }

        match next.transport {
            McpTransport::Http => {
                if let Some(url) = patch.url.as_deref() {
                    let url = unmask_url_query(url, &next.url).map_err(StoreError::Invalid)?;
                    next.url = validate_url(&url).map_err(StoreError::Invalid)?;
                }
                if let Some(headers) = patch.headers.0.as_deref() {
                    next.headers = validate_headers(headers).map_err(StoreError::Invalid)?;
                }
                if next.url.trim().is_empty() {
                    return Err(StoreError::Invalid("an HTTP MCP server requires a URL".into()));
                }
            }
            McpTransport::Stdio => {
                if let Some(command) = patch.command.as_deref() {
                    next.command = validate_command(command).map_err(StoreError::Invalid)?;
                }
                if let Some(args) = patch.args.0.as_deref() {
                    next.args = validate_args(args).map_err(StoreError::Invalid)?;
                }
                if let Some(block) = patch.env.as_deref() {
                    next.env = parse_env(block).map_err(StoreError::Invalid)?;
                }
                if next.command.trim().is_empty() {
                    return Err(StoreError::Invalid(
                        "a stdio MCP server requires an executable command".into(),
                    ));
                }
            }
        }

        if let Some(prev) = prev_snapshot {
            if next.runtime_config() != prev.runtime_config() {
                next.last_check = None;
            }
        }
        if next.created_at.is_empty() {
            next.created_at = now.clone();
        }
        if next.generation.is_empty() {
            next.generation = new_generation();
        }
        next.updated_at = now;

        let encoded = serde_json::to_string(&next).map_err(|error| StoreError::Internal(error.to_string()))?;
        db.put_mcp_server_row(id, &encoded)
            .map_err(|error| StoreError::Internal(format!("cannot save MCP server: {error}")))?;
        let saved = next
            .into_server(id)
            .ok_or_else(|| StoreError::Invalid("MCP server configuration is incomplete".to_string()))?;
        Ok((saved, created))
    }

    /// Delete the MCP server `id` and return its previous configuration when it
    /// existed.
    pub fn remove(&self, id: &str) -> Result<Option<McpServer>, String> {
        if validate_server_id(id).is_err() {
            return Ok(None);
        }
        let _writing = WRITES.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let db = droppen_instance::db::at(&self.0);
        let existing = db
            .get_mcp_server_row(id)
            .and_then(|raw| serde_json::from_str::<Stored>(&raw).ok())
            .and_then(|stored| stored.into_server(id));
        if existing.is_none() {
            return Ok(None);
        }
        db.delete_mcp_server_row(id)
            .map_err(|error| format!("cannot remove MCP server: {error}"))?;
        Ok(existing)
    }

    /// Persist `check` as `server`'s `last_check` unless its runtime config
    /// changed while the check ran. Returns `true` when persisted.
    pub fn record_check(&self, server: &McpServer, check: &McpServerCheck) -> bool {
        let _writing = WRITES.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let db = droppen_instance::db::at(&self.0);
        let Some(mut stored) = db
            .get_mcp_server_row(&server.id)
            .and_then(|raw| serde_json::from_str::<Stored>(&raw).ok())
        else {
            return false;
        };
        if stored.runtime_config() != server.runtime_config() {
            return false;
        }
        stored.last_check = Some(check.clone());
        match serde_json::to_string(&stored) {
            Ok(encoded) => db.put_mcp_server_row(&server.id, &encoded).is_ok(),
            Err(_) => false,
        }
    }

    /// Every secret value across all MCP servers configured in this instance,
    /// together with whether every stored row parsed cleanly.
    ///
    /// A row this binary cannot parse (one a newer release wrote, say) still
    /// gives up what looks like a credential in it: header and env values and
    /// URL query values, read from the JSON as it is ([`loose_row_secrets`]).
    pub fn try_all_secrets(&self) -> Result<(Vec<String>, bool), String> {
        let rows = droppen_instance::db::at(&self.0)
            .try_list_mcp_server_rows()
            .map_err(|error| error.to_string())?;
        let mut all_parsed = true;
        let mut secrets = Vec::new();
        for (id, raw) in rows {
            let parsed = validate_server_id(&id)
                .ok()
                .and_then(|()| serde_json::from_str::<Stored>(&raw).ok())
                .and_then(|stored| stored.into_server(&id));
            match parsed {
                Some(server) => secrets.extend(server.secret_values()),
                None => {
                    all_parsed = false;
                    tracing::warn!("mcp: an mcp_servers row does not parse; redacting its credential-shaped values");
                    secrets.extend(loose_row_secrets(&raw));
                }
            }
        }
        Ok((secrets, all_parsed))
    }
}

/// Credential-shaped values of a stored row this binary cannot parse: every
/// `value` string under `headers` and `env`, and the query values of `url`.
fn loose_row_secrets(raw: &str) -> Vec<String> {
    let Ok(row) = serde_json::from_str::<serde_json::Value>(raw) else {
        return Vec::new();
    };
    let mut secrets: Vec<String> = ["headers", "env"]
        .iter()
        .filter_map(|field| row.get(field)?.as_array())
        .flatten()
        .filter_map(|pair| pair.get("value")?.as_str())
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .collect();
    if let Some(url) = row.get("url").and_then(serde_json::Value::as_str) {
        secrets.extend(url_query_secrets(url));
    }
    secrets
}

#[cfg(test)]
mod tests;
