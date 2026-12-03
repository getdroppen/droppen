//! Thin Claude-specific wrapper over [`droppen_provider::children`].
//!
//! Supplies Claude's MCP config file locations (`~/.claude.json`, managed/local
//! Claude root `.claude.json`, `<cwd>/.mcp.json`, and the session's injected
//! `claude-<id>.json`) to the shared fail-closed descendant detector and
//! post-exit archive cleanup helper.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use droppen_instance::paths::{ClaudeRoot, Paths};

pub(super) use droppen_provider::children::{
    capture_startup_children, format_child_ceiling_notice, terminate_verified_children, ChildProcess,
    ProcessTableCache, StartupChildren, CHILD_TERM_GRACE,
};

fn claude_mcp_config_files(mcp_config_path: Option<&Path>, paths: &Paths, cwd: Option<&Path>) -> Vec<PathBuf> {
    let mut files = Vec::new();
    if let Some(path) = mcp_config_path {
        files.push(path.to_path_buf());
    }
    files.push(paths.home.join(".claude.json"));
    let roots = crate::claude_roots::ClaudeRoots::of(paths);
    files.push(roots.dir(ClaudeRoot::Managed).join(".claude.json"));
    files.push(roots.dir(ClaudeRoot::Local).join(".claude.json"));
    if let Some(cwd) = cwd {
        files.push(cwd.join(".mcp.json"));
    }
    files
}

/// List live non-MCP descendant processes under `cli_pid`, or `Err(())` when
/// `cli_pid <= 1` or the process table cannot be read.
pub(super) async fn list_non_mcp_descendants(
    cache: &ProcessTableCache,
    cli_pid: u32,
    mcp_config_path: Option<&Path>,
    paths: &Arc<Paths>,
    cwd: Option<&Path>,
) -> Result<Vec<ChildProcess>, ()> {
    let files = claude_mcp_config_files(mcp_config_path, paths, cwd);
    droppen_provider::children::list_non_mcp_descendants(cache, cli_pid, files, &[]).await
}

/// Like [`list_non_mcp_descendants`], requiring a snapshot captured at or after
/// `min_at` so idle checks never reuse a stale pre-turn snapshot.
pub(super) async fn list_non_mcp_descendants_since(
    cache: &ProcessTableCache,
    cli_pid: u32,
    mcp_config_path: Option<&Path>,
    paths: &Arc<Paths>,
    cwd: Option<&Path>,
    min_at: std::time::Instant,
) -> Result<Vec<ChildProcess>, ()> {
    let files = claude_mcp_config_files(mcp_config_path, paths, cwd);
    droppen_provider::children::list_non_mcp_descendants_since(cache, cli_pid, files, &[], min_at).await
}
