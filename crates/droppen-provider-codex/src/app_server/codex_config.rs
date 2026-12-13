//! Read-only discovery of Codex's existing `[mcp_servers.*]` entries,
//! deterministic collision-free mount-name resolution, and config-error
//! classification for spawn-time fallback.
//!
//! Codex deep-merges `-c mcp_servers.<id>={...}` onto any existing
//! `[mcp_servers.<id>]` table in its configuration layers
//! (`/etc/codex/config.toml`, `/etc/codex/managed_config.toml`,
//! `$CODEX_HOME/config.toml`, and trusted project `.codex/config.toml` files).
//! When a user already defines `<id>` as HTTP (`url`), merging `command` fails
//! Codex startup with `url is not supported for stdio`; when the user defines
//! `<id>` as stdio, merging leaks the user's `enabled`, `enabled_tools`, `env`,
//! and `cwd` keys into Droppen's bridge entry.
//!
//! To keep user files untouched and let enabled Droppen servers win without
//! colliding, any server whose id already appears in an active Codex config
//! layer is paired with:
//! 1. Disabling the user entry for this session (`-c mcp_servers.<id>.enabled=false`
//!    for global/user layers, or `config: {"mcp_servers.<id>.enabled": false}` on
//!    `thread/start` and `thread/resume` for project-only layers so bootstrap
//!    reloads without a project `cwd` never hit `invalid transport`).
//! 2. Mounting Droppen's bridge under a deterministic non-colliding alias
//!    (`<id>-droppen`, `<id>-droppen-2`, ...), with the same alias key used in
//!    `codex-<shim>.json`.
//!
//! If any active Codex config layer cannot be read completely (oversized,
//! unreadable/permission-denied, non-UTF-8, or invalid TOML), Droppen treats
//! unknown entries as potentially colliding: every Droppen server is mounted
//! under a `<id>-droppen` alias while emitting `enabled=false` only for
//! collisions that were positively discovered.

use std::collections::{HashMap, HashSet};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

use droppen_base::process_env::Env;
use droppen_instance::paths::Paths;
use droppen_provider::StdioMcpServer;

use crate::sessions::codex::CodexHome;

/// Maximum bytes read from any single Codex `config.toml` layer (1 MiB).
const MAX_CODEX_TOML_BYTES: u64 = 1024 * 1024;

/// Maximum bytes read from `.git` pointer files or `commondir` files (4 KiB).
const MAX_GIT_POINTER_BYTES: u64 = 4096;

/// System-wide Codex configuration paths on Unix hosts (lowest to highest).
#[cfg(unix)]
const SYSTEM_CODEX_CONFIGS: &[&str] = &["/etc/codex/config.toml", "/etc/codex/managed_config.toml"];

/// Existing `[mcp_servers.*]` keys discovered read-only from the config layers
/// Codex will actually load for a spawn.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ExistingCodexMcp {
    /// Server keys defined in global/user/managed layers
    /// (`/etc/codex/config.toml`, `/etc/codex/managed_config.toml`,
    /// `$CODEX_HOME/config.toml`). These can be disabled with CLI `-c`.
    pub(crate) global: HashSet<String>,
    /// Server keys defined only in trusted project `.codex/config.toml` layers
    /// along `cwd`. These are disabled via per-thread `thread/start` /
    /// `thread/resume` `config` so global bootstrap reloads stay valid.
    pub(crate) project: HashSet<String>,
    /// True when at least one active Codex config layer existed (or could not
    /// be stated due to permissions) but could not be read/parsed completely
    /// (exceeded size limit, permission denied, non-UTF-8, or TOML parse error).
    pub(crate) has_unreadable_layer: bool,
}

/// Which Codex configuration scope holds a colliding `[mcp_servers.<id>]` entry
/// that Droppen should disable for this session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DisableScope {
    /// No pre-existing Codex config entry collides with this Droppen server.
    None,
    /// Collides with a global/user/managed layer; disable via CLI `-c`.
    Global,
    /// Collides only with a trusted project `.codex/config.toml`; disable via
    /// `thread/start` / `thread/resume` `config`.
    Project,
}

/// One Droppen extra MCP server resolved against [`ExistingCodexMcp`].
#[derive(Clone, Debug)]
pub(crate) struct ResolvedCodexServer {
    /// Original Droppen server descriptor (`server.name` is the canonical slug).
    pub(crate) server: StdioMcpServer,
    /// Key under `mcp_servers` in Codex and under `"servers"` in `codex-<shim>.json`.
    pub(crate) mount_key: String,
    /// How to disable the colliding user entry for this session, if any.
    pub(crate) disable: DisableScope,
}

enum ParseLayer {
    Missing,
    Parsed(toml::Value),
    Unreadable,
}

/// Read-only discovery of all `[mcp_servers.*]` keys Codex will load for a
/// session starting in `cwd` with environment `env`.
pub(crate) fn discover_existing_codex_mcp(paths: &Paths, env: &Env, cwd: &Path) -> ExistingCodexMcp {
    let mut existing = ExistingCodexMcp::default();
    let mut project_trust: HashMap<PathBuf, bool> = HashMap::new();
    let mut root_markers: Vec<String> = vec![".git".to_string()];

    #[cfg(unix)]
    for system_path in SYSTEM_CODEX_CONFIGS {
        if !read_global_layer(Path::new(system_path), &mut existing.global, &mut project_trust, &mut root_markers) {
            existing.has_unreadable_layer = true;
        }
    }

    let user_config = resolve_codex_config_path(paths, env);
    if !read_global_layer(&user_config, &mut existing.global, &mut project_trust, &mut root_markers) {
        existing.has_unreadable_layer = true;
    }

    let trusted_projects: HashSet<PathBuf> = project_trust.into_iter().filter_map(|(dir, trusted)| trusted.then_some(dir)).collect();

    let (project_layers, stat_failed) = trusted_project_config_paths(cwd, &trusted_projects, &root_markers);
    if stat_failed {
        existing.has_unreadable_layer = true;
    }
    for layer in project_layers {
        match read_mcp_server_keys(&layer) {
            Some(keys) => {
                for key in keys {
                    if !existing.global.contains(&key) {
                        existing.project.insert(key);
                    }
                }
            }
            None => {
                existing.has_unreadable_layer = true;
            }
        }
    }

    existing
}

/// Resolve deterministic, collision-free mount keys and per-session disable
/// overrides for every valid extra MCP server.
///
/// When `force_alias_all` or `existing.has_unreadable_layer` is true, servers
/// with no positively discovered collision are still mounted under `<id>-droppen`
/// aliases without emitting `enabled=false` for unknown entries.
pub(crate) fn resolve_codex_mounts(
    servers: Vec<StdioMcpServer>,
    existing: &ExistingCodexMcp,
    reserved: &HashSet<String>,
    force_alias_all: bool,
) -> Vec<ResolvedCodexServer> {
    let mut occupied: HashSet<String> = HashSet::new();
    occupied.extend(existing.global.iter().cloned());
    occupied.extend(existing.project.iter().cloned());
    occupied.extend(reserved.iter().cloned());
    for server in &servers {
        occupied.insert(server.name.clone());
    }

    let alias_unmatched = force_alias_all || existing.has_unreadable_layer;
    let mut resolved = Vec::with_capacity(servers.len());
    for server in servers {
        let disable = if existing.global.contains(&server.name) {
            DisableScope::Global
        } else if existing.project.contains(&server.name) {
            DisableScope::Project
        } else {
            DisableScope::None
        };
        let mount_key = if disable != DisableScope::None || alias_unmatched {
            pick_non_colliding_alias(&server.name, &mut occupied)
        } else {
            server.name.clone()
        };
        resolved.push(ResolvedCodexServer { server, mount_key, disable });
    }
    resolved
}

/// Whether `message` (from a Codex JSON-RPC error or startup stderr) indicates
/// a Codex configuration load failure involving `mcp_servers.*`.
///
/// Intentionally does **not** trust the server key named in Codex's error text:
/// when a merged config is invalid, Codex falls back to defaults plus `-c`
/// overrides and reports `invalid transport` on the first `-c <id>.enabled=false`
/// entry rather than the colliding server.
pub(crate) fn is_mcp_config_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    if !lower.contains("mcp_servers.") {
        return false;
    }
    lower.contains("configuration")
        || lower.contains("config")
        || lower.contains("invalid transport")
        || lower.contains("not supported for stdio")
        || lower.contains("not supported for streamable")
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

/// Parse a global/user/managed Codex `config.toml`, collecting `[mcp_servers]`
/// keys, `[projects.<path>]` trust levels, and `project_root_markers`.
///
/// Returns `true` when the layer was missing or read completely; `false` when
/// the file existed (or could not be opened due to permissions) but could not
/// be read or parsed completely.
fn read_global_layer(path: &Path, keys: &mut HashSet<String>, project_trust: &mut HashMap<PathBuf, bool>, root_markers: &mut Vec<String>) -> bool {
    let parsed = match parse_codex_toml(path) {
        ParseLayer::Missing => return true,
        ParseLayer::Unreadable => return false,
        ParseLayer::Parsed(val) => val,
    };
    if let Some(servers) = parsed.get("mcp_servers").and_then(toml::Value::as_table) {
        for key in servers.keys() {
            keys.insert(key.clone());
        }
    }
    if let Some(markers) = parsed.get("project_root_markers").and_then(toml::Value::as_array) {
        let parsed_markers: Vec<String> = markers
            .iter()
            .filter_map(toml::Value::as_str)
            .filter(|m| !m.is_empty())
            .map(str::to_string)
            .collect();
        *root_markers = parsed_markers;
    }
    if let Some(projects) = parsed.get("projects").and_then(toml::Value::as_table) {
        for (dir, entry) in projects {
            let Some(level) = entry.as_table().and_then(|t| t.get("trust_level")).and_then(toml::Value::as_str) else {
                continue;
            };
            let trusted = level == "trusted";
            let raw = PathBuf::from(dir);
            if let Ok(canon) = std::fs::canonicalize(&raw) {
                project_trust.insert(canon, trusted);
            }
            project_trust.insert(raw, trusted);
        }
    }
    true
}

/// Parse `[mcp_servers]` keys from a project `.codex/config.toml`.
///
/// Returns `Some(keys)` when missing or parsed cleanly, and `None` when the
/// file was unreadable, oversized, non-UTF-8, or failed TOML parsing.
fn read_mcp_server_keys(path: &Path) -> Option<Vec<String>> {
    let parsed = match parse_codex_toml(path) {
        ParseLayer::Missing => return Some(Vec::new()),
        ParseLayer::Unreadable => return None,
        ParseLayer::Parsed(val) => val,
    };
    Some(
        parsed
            .get("mcp_servers")
            .and_then(toml::Value::as_table)
            .map(|table| table.keys().cloned().collect())
            .unwrap_or_default(),
    )
}

/// When `dir/.git` is a gitdir pointer file (e.g. a git worktree), follow
/// `gitdir:` and optional `commondir` back to the enclosing main repository
/// root so trust configured on the main repo applies to its worktrees,
/// matching Codex CLI's git-common-dir trust check.
fn resolve_git_common_root(dir: &Path) -> Option<PathBuf> {
    let dot_git = dir.join(".git");
    if !dot_git.is_file() {
        return None;
    }
    let content = read_small_text(&dot_git, MAX_GIT_POINTER_BYTES)?;
    let gitdir_raw = content.lines().find_map(|line| line.trim().strip_prefix("gitdir:"))?.trim();
    if gitdir_raw.is_empty() {
        return None;
    }
    let gitdir = {
        let candidate = PathBuf::from(gitdir_raw);
        if candidate.is_absolute() {
            candidate
        } else {
            dir.join(candidate)
        }
    };
    let common_dir = match read_small_text(&gitdir.join("commondir"), MAX_GIT_POINTER_BYTES) {
        Some(rel) if !rel.trim().is_empty() => {
            let rel_path = PathBuf::from(rel.trim());
            if rel_path.is_absolute() {
                rel_path
            } else {
                gitdir.join(rel_path)
            }
        }
        _ => gitdir,
    };
    let resolved = std::fs::canonicalize(&common_dir).unwrap_or(common_dir);
    let root = resolved.parent()?.to_path_buf();
    Some(std::fs::canonicalize(&root).unwrap_or(root))
}

/// Collect `.codex/config.toml` paths Codex will load for `cwd` based on the
/// trusted project roots and `project_root_markers` from global/user config.
///
/// Mirrors Codex CLI's project layer resolution:
/// 1. Walk upward from `cwd` until a directory containing any configured
///    `project_root_markers` (default `[".git"]`); if none is found (or markers
///    are empty), only `cwd` is considered.
/// 2. Check trust from outermost to innermost along `[root, ..., cwd]`,
///    resolving git worktree `.git` files via `gitdir:` + `commondir` back to
///    the main repository root.
/// 3. Load `.codex/config.toml` only from the shallowest trusted directory
///    down to `cwd` (never from untrusted ancestors above a trusted subdir).
///
/// Also returns `stat_failed = true` if checking any candidate path failed with
/// a non-`NotFound` error (such as permission denied on `.codex/`).
fn trusted_project_config_paths(cwd: &Path, trusted_projects: &HashSet<PathBuf>, root_markers: &[String]) -> (Vec<PathBuf>, bool) {
    if trusted_projects.is_empty() {
        return (Vec::new(), false);
    }
    let start = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());

    let mut chain = Vec::new();
    if root_markers.is_empty() {
        chain.push(start);
    } else {
        let mut current = Some(start.as_path());
        let mut found_root = false;
        while let Some(dir) = current {
            chain.push(dir.to_path_buf());
            if root_markers.iter().any(|marker| dir.join(marker).exists()) {
                found_root = true;
                break;
            }
            current = dir.parent();
        }
        if !found_root {
            chain.truncate(1);
        }
    }

    // Order outermost -> innermost: [project_root, ..., cwd].
    chain.reverse();

    let first_trusted = chain.iter().enumerate().position(|(idx, dir)| {
        trusted_projects.contains(dir) || (idx == 0 && resolve_git_common_root(dir).is_some_and(|root| trusted_projects.contains(&root)))
    });
    let Some(start_idx) = first_trusted else {
        return (Vec::new(), false);
    };

    let mut paths = Vec::new();
    let mut stat_failed = false;
    for dir in &chain[start_idx..] {
        let candidate = dir.join(".codex").join("config.toml");
        match std::fs::metadata(&candidate) {
            Ok(meta) if meta.is_file() => paths.push(candidate),
            Ok(_) => {}
            Err(err) if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
            Err(_) => {
                tracing::warn!(path = %candidate.display(), "cannot inspect Codex project config.toml; treating layer as potentially colliding");
                stat_failed = true;
            }
        }
    }
    (paths, stat_failed)
}

fn read_small_text(path: &Path, max_bytes: u64) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(max_bytes + 1).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > max_bytes {
        return None;
    }
    String::from_utf8(buf).ok()
}

/// Bounded read-only TOML parse of one Codex config file. Never logs file
/// contents, URLs, headers, or credentials.
fn parse_codex_toml(path: &Path) -> ParseLayer {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(err) if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => return ParseLayer::Missing,
        Err(_) => {
            tracing::warn!(path = %path.display(), "cannot open Codex config.toml; treating layer as potentially colliding");
            return ParseLayer::Unreadable;
        }
    };
    let mut buf = Vec::new();
    if file.take(MAX_CODEX_TOML_BYTES + 1).read_to_end(&mut buf).is_err() {
        tracing::warn!(path = %path.display(), "cannot read Codex config.toml; treating layer as potentially colliding");
        return ParseLayer::Unreadable;
    }
    if buf.len() as u64 > MAX_CODEX_TOML_BYTES {
        tracing::warn!(path = %path.display(), "Codex config.toml exceeds size limit; treating layer as potentially colliding");
        return ParseLayer::Unreadable;
    }
    let raw = match String::from_utf8(buf) {
        Ok(raw) => raw,
        Err(_) => {
            tracing::warn!(path = %path.display(), "Codex config.toml is not valid UTF-8; treating layer as potentially colliding");
            return ParseLayer::Unreadable;
        }
    };
    match toml::from_str::<toml::Value>(&raw) {
        Ok(val) => ParseLayer::Parsed(val),
        Err(_) => {
            tracing::warn!(path = %path.display(), "Codex config.toml failed TOML parse; treating layer as potentially colliding");
            ParseLayer::Unreadable
        }
    }
}
