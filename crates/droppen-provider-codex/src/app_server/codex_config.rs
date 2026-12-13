//! Read-only discovery of Codex's existing `[mcp_servers.*]` entries and
//! deterministic collision-free mount-name resolution.
//!
//! Codex deep-merges `-c mcp_servers.<id>={...}` onto any existing
//! `[mcp_servers.<id>]` table in its configuration layers (`$CODEX_HOME/config.toml`,
//! `/etc/codex/config.toml`, and trusted project `.codex/config.toml` files).
//! When a user already defines `<id>` as HTTP (`url`), merging `command` fails
//! Codex startup with `url is not supported for stdio`; when the user defines
//! `<id>` as stdio, merging leaks the user's `enabled`, `enabled_tools`, `env`,
//! and `cwd` keys into Droppen's bridge entry.
//!
//! To keep user files untouched and let enabled Droppen servers win without
//! colliding, any server whose id already appears in an active Codex config
//! layer is paired with:
//! 1. Disabling the user entry for this session (`-c mcp_servers.<id>.enabled=false`
//!    for global/user entries, or `config: {"mcp_servers.<id>.enabled": false}` on
//!    `thread/start` and `thread/resume` for project-only entries so bootstrap
//!    reloads without a project `cwd` never hit `invalid transport`).
//! 2. Mounting Droppen's bridge under a deterministic non-colliding alias
//!    (`<id>-droppen`, `<id>-droppen-2`, ...), with the same alias key used in
//!    `codex-<shim>.json`.

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};

use droppen_base::process_env::Env;
use droppen_instance::paths::Paths;
use droppen_provider::StdioMcpServer;

use crate::sessions::codex::CodexHome;

/// Maximum bytes read from any single Codex `config.toml` layer (1 MiB).
const MAX_CODEX_TOML_BYTES: u64 = 1024 * 1024;

/// System-wide Codex configuration path on Unix hosts.
#[cfg(unix)]
const SYSTEM_CODEX_CONFIG: &str = "/etc/codex/config.toml";

/// Existing `[mcp_servers.*]` keys discovered read-only from the config layers
/// Codex will actually load for a spawn.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ExistingCodexMcp {
    /// Server keys defined in global/user layers (`$CODEX_HOME/config.toml` or
    /// `/etc/codex/config.toml`). These can be disabled with CLI `-c`.
    pub(crate) global: HashSet<String>,
    /// Server keys defined only in trusted project `.codex/config.toml` layers
    /// along `cwd`. These are disabled via per-thread `thread/start` /
    /// `thread/resume` `config` so global bootstrap reloads stay valid.
    pub(crate) project: HashSet<String>,
}

/// One Droppen extra MCP server resolved against [`ExistingCodexMcp`].
#[derive(Clone, Debug)]
pub(crate) struct ResolvedCodexServer {
    /// Original Droppen server descriptor (`server.name` is the canonical slug).
    pub(crate) server: StdioMcpServer,
    /// Key under `mcp_servers` in Codex and under `"servers"` in `codex-<shim>.json`.
    pub(crate) mount_key: String,
    /// Emit `-c mcp_servers.<server.name>.enabled=false` on the CLI argv.
    pub(crate) disable_global: bool,
    /// Emit `"mcp_servers.<server.name>.enabled": false` on `thread/start` / `thread/resume`.
    pub(crate) disable_project: bool,
}

/// Read-only discovery of all `[mcp_servers.*]` keys Codex will load for a
/// session starting in `cwd` with environment `env`.
pub(crate) fn discover_existing_codex_mcp(paths: &Paths, env: &Env, cwd: &Path) -> ExistingCodexMcp {
    let mut existing = ExistingCodexMcp::default();
    let mut trusted_projects: HashSet<PathBuf> = HashSet::new();

    #[cfg(unix)]
    read_global_layer(Path::new(SYSTEM_CODEX_CONFIG), &mut existing.global, &mut trusted_projects);

    let user_config = resolve_codex_config_path(paths, env);
    read_global_layer(&user_config, &mut existing.global, &mut trusted_projects);

    for layer in trusted_project_config_paths(cwd, &trusted_projects) {
        for key in read_mcp_server_keys(&layer) {
            if !existing.global.contains(&key) {
                existing.project.insert(key);
            }
        }
    }

    existing
}

/// Resolve deterministic, collision-free mount keys and per-session disable
/// overrides for every valid extra MCP server.
pub(crate) fn resolve_codex_mounts(
    servers: Vec<StdioMcpServer>,
    existing: &ExistingCodexMcp,
    reserved: &HashSet<String>,
) -> Vec<ResolvedCodexServer> {
    let mut occupied: HashSet<String> = HashSet::new();
    occupied.extend(existing.global.iter().cloned());
    occupied.extend(existing.project.iter().cloned());
    occupied.extend(reserved.iter().cloned());
    for server in &servers {
        occupied.insert(server.name.clone());
    }

    let mut resolved = Vec::with_capacity(servers.len());
    for server in servers {
        let in_global = existing.global.contains(&server.name);
        let in_project = !in_global && existing.project.contains(&server.name);
        let mount_key = if in_global || in_project {
            pick_non_colliding_alias(&server.name, &mut occupied)
        } else {
            server.name.clone()
        };
        resolved.push(ResolvedCodexServer {
            server,
            mount_key,
            disable_global: in_global,
            disable_project: in_project,
        });
    }
    resolved
}

/// Pick the first deterministic alias (`<id>-droppen`, `<id>-droppen-2`, ...)
/// not present in `occupied`, and insert it into `occupied`.
fn pick_non_colliding_alias(id: &str, occupied: &mut HashSet<String>) -> String {
    let first = format!("{id}-droppen");
    if occupied.insert(first.clone()) {
        return first;
    }
    let mut n: u64 = 2;
    loop {
        let candidate = format!("{id}-droppen-{n}");
        if occupied.insert(candidate.clone()) {
            return candidate;
        }
        n += 1;
    }
}

/// Resolve `<CODEX_HOME>/config.toml`, honoring a non-empty `CODEX_HOME` in
/// the spawned child environment and falling back to `paths`' `~/.codex/config.toml`.
fn resolve_codex_config_path(paths: &Paths, env: &Env) -> PathBuf {
    if let Some(custom) = env.get("CODEX_HOME").map(|s| s.trim()).filter(|s| !s.is_empty()) {
        return PathBuf::from(custom).join("config.toml");
    }
    CodexHome::of(paths).config()
}

/// Parse a global/user Codex `config.toml`, collecting `[mcp_servers]` keys and
/// `[projects.<path>]` entries with `trust_level = "trusted"`.
fn read_global_layer(path: &Path, keys: &mut HashSet<String>, trusted_projects: &mut HashSet<PathBuf>) {
    let Some(parsed) = parse_codex_toml(path) else {
        return;
    };
    if let Some(servers) = parsed.get("mcp_servers").and_then(toml::Value::as_table) {
        for key in servers.keys() {
            keys.insert(key.clone());
        }
    }
    if let Some(projects) = parsed.get("projects").and_then(toml::Value::as_table) {
        for (dir, entry) in projects {
            let trusted = entry
                .as_table()
                .and_then(|t| t.get("trust_level"))
                .and_then(toml::Value::as_str)
                == Some("trusted");
            if trusted {
                let raw = PathBuf::from(dir);
                if let Ok(canon) = std::fs::canonicalize(&raw) {
                    trusted_projects.insert(canon);
                }
                trusted_projects.insert(raw);
            }
        }
    }
}

/// Parse `[mcp_servers]` keys from a project `.codex/config.toml`.
fn read_mcp_server_keys(path: &Path) -> Vec<String> {
    let Some(parsed) = parse_codex_toml(path) else {
        return Vec::new();
    };
    parsed
        .get("mcp_servers")
        .and_then(toml::Value::as_table)
        .map(|table| table.keys().cloned().collect())
        .unwrap_or_default()
}

/// Collect `.codex/config.toml` paths Codex will load for `cwd` based on the
/// trusted project roots from global/user config.
fn trusted_project_config_paths(cwd: &Path, trusted_projects: &HashSet<PathBuf>) -> Vec<PathBuf> {
    if trusted_projects.is_empty() {
        return Vec::new();
    }
    let start = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());

    // Walk up to the enclosing git root (if any); outside a git repo, only
    // `cwd` itself is a project root candidate.
    let mut chain = Vec::new();
    let mut current = Some(start.as_path());
    let mut found_git_root = false;
    while let Some(dir) = current {
        chain.push(dir.to_path_buf());
        if dir.join(".git").exists() {
            found_git_root = true;
            break;
        }
        current = dir.parent();
    }
    if !found_git_root {
        chain.truncate(1);
    }

    // Codex only loads project `.codex/config.toml` files when `cwd` or an
    // ancestor up to the git root is marked `trust_level = "trusted"`.
    let is_trusted = chain.iter().any(|dir| trusted_projects.contains(dir));
    if !is_trusted {
        return Vec::new();
    }

    chain.reverse();
    chain
        .into_iter()
        .map(|dir| dir.join(".codex").join("config.toml"))
        .filter(|p| p.is_file())
        .collect()
}

/// Bounded read-only TOML parse of one Codex config file. Never logs file
/// contents, URLs, headers, or credentials.
fn parse_codex_toml(path: &Path) -> Option<toml::Value> {
    let file = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    if file.take(MAX_CODEX_TOML_BYTES + 1).read_to_end(&mut buf).is_err() {
        return None;
    }
    if buf.len() as u64 > MAX_CODEX_TOML_BYTES {
        tracing::warn!(path = %path.display(), "Codex config.toml exceeds size limit; skipping MCP collision scan");
        return None;
    }
    let raw = match String::from_utf8(buf) {
        Ok(raw) => raw,
        Err(_) => {
            tracing::warn!(path = %path.display(), "Codex config.toml is not valid UTF-8; skipping MCP collision scan");
            return None;
        }
    };
    match toml::from_str::<toml::Value>(&raw) {
        Ok(val) => Some(val),
        Err(_) => {
            tracing::warn!(path = %path.display(), "Codex config.toml failed TOML parse; skipping MCP collision scan");
            None
        }
    }
}
