//! Consolidated integration test binary for `droppen-server`.
//!
//! Grouping tests that share the standard fake-CLI environment into one
//! integration binary avoids linking the full server dependency graph dozens
//! of times per build. Tests that mutate process-global environment variables
//! (`push`, `watchdog`, `wizards`, `wizard_without_cli`) stay in separate
//! binaries so `cargo test` remains race-free even without `nextest`.

#[path = "../support/mod.rs"]
pub mod support;
pub use support::common;

mod accounts;
mod acp;
mod acp_mcp;
mod agents_approvals;
mod agents_status;
mod agy_mcp;
mod apps;
mod archived_permission_picks;
mod attention;
mod auth;
mod chats;
mod chats_cli;
mod claude_mcp;
mod cli_argv;
mod cli_choice;
mod codex;
mod codex_archive;
mod codex_mcp;
mod codex_mcp_stdio_reclaim;
mod cold_resume;
mod drive;
mod enroll_lock;
mod exit_after_turn;
mod exit_after_turn_config;
mod files;
mod global_feed;
mod inject;
mod inject_restart;
mod key_compat;
mod live_permission_pick;
mod loopback_proxy;
mod mcp_proxy;
mod mcp_servers;
mod mcp_stub;
mod origin;
mod ownership;
mod probe;
mod pty_shim;
mod quota;
mod self_update;
mod session_inputs;
mod session_shim;
mod spawn_env;
mod stats;
mod storage;
mod subagents;
mod terminals;
mod worktrees;
