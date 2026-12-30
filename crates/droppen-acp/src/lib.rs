//! Shared Agent Client Protocol (ACP) client, wire connection, option parser,
//! and JSONL transcript engine.
//!
//! Both `droppen-provider-acp` (user-configured generic ACP agents) and
//! `droppen-provider-agy` (first-class Antigravity provider) build on this
//! crate without depending on one another.

#![deny(missing_docs, unreachable_pub)]

pub mod client;
pub mod conn;
pub mod launch;
pub mod mcp;
pub mod option_cache;
pub mod options;
pub mod permissions;
pub mod protocol;
pub mod runtime;
pub mod store;
#[cfg(any(test, feature = "test-support"))]
pub mod testing;
pub mod transcript;
pub mod waiting;

use std::path::{Path, PathBuf};

use droppen_base::process_env::{clean_env_bare, Env};

/// What a session's replay is made of, for the caller to translate.
pub type Replay = Vec<protocol::SessionUpdate>;

/// The working directory as ACP wants it: absolute.
pub fn absolute(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// Augment a `PATH` string with standard user/system tool directories so CLIs
/// installed outside a minimal launchd/systemd `PATH` are still found.
pub fn augment_path(current: &str, home: &Path) -> String {
    let mut dirs: Vec<String> = current.split(':').filter(|s| !s.is_empty()).map(str::to_owned).collect();
    let mut seen: std::collections::HashSet<String> = dirs.iter().cloned().collect();
    for dir in droppen_search_path::base_dirs(home) {
        let dir = dir.to_string_lossy().into_owned();
        if seen.insert(dir.clone()) {
            dirs.push(dir);
        }
    }
    dirs.join(":")
}

/// The base environment for looking up, checking and launching an ACP agent:
/// [`clean_env_bare`] with standard user/system tool directories (such as
/// `~/.local/bin` and Homebrew) appended as fallback on `PATH`.
pub fn acp_base_env(home: &Path) -> Env {
    let mut env = clean_env_bare();
    let current = env.get("PATH").map(String::as_str).unwrap_or("");
    let augmented = augment_path(current, home);
    if !augmented.is_empty() {
        env.insert("PATH".to_string(), augmented);
    }
    env
}
