//! Restart-safe CLI drivers: Claude stream-json and Codex App Server.
//!
//! Both residents use the protocol-agnostic session shim. Legacy codex exec
//! runs are still adopted by PID until they finish, but no new exec is spawned.

#[cfg(test)]
use std::sync::Arc;
#[cfg(test)]
use std::time::Duration;

#[cfg(test)]
use droppen_sessions::{InjectionRunState, Source};

mod adoption;
mod budget;
pub mod chat_attachments;
pub mod children;
pub mod common;
mod decoration;
pub mod drafts;
pub mod gate;
mod host;
pub mod idle_exit;
pub mod models;
mod operations;
mod options;
pub mod pending;
pub mod permissions;
mod prompt_store;
pub mod questions;
pub mod receipts;
mod registry;
pub mod rotation;
pub mod runs;
pub mod shim;
#[cfg(any(test, feature = "test-support"))]
pub mod testing;
mod traits;

pub use adoption::{signal_name, Adopted};
pub use budget::{agent_open_budget, AGENT_OPEN_BUDGET, AGENT_OPEN_TRIES, AGENT_RESTART_SLACK, AGENT_START_TIMEOUT};
pub use common::{AnswerOutcome, ApplyOutcome, PermissionOutcome, PermissionReply, Phase, QueueOutcome, Reply, ResidentState, StopTaskOutcome};
pub use decoration::{ExtraMcp, McpLease, SpawnDecoration, StdioMcpServer};
pub use gate::{SessionLease, SpawnGate, SpawnPermit};
pub use host::{env_ms, DriverStatesBuilder, InjectionRegistry, LivePermission, LivePermissionPolicy, ProviderRuns, RunEntry, RunHost, RunState};
pub use operations::{first_ahead_push, Sent};
pub use options::{
    attachment_suffix, claude_prompt, require_provider, AccountChoice, AccountFrom, InjectError, Picks, Placement, QueueAt, SendOptions,
};
pub use registry::{
    has_work_in_flight, ArchiveCleanup, ArchiveRefusal, Capabilities, ContinueError, PickedChoice, Provider, ProviderRegistry, Run, SendTo,
    StartAt,
};
pub use traits::{Alerts, ExtraSecrets, LastModelLookupError, PermissionPicks, SessionFeeds, StalePicks, WrittenAt};

// Crate items that `testing` and the tests below reach through the crate root.
#[cfg(any(test, feature = "test-support"))]
use adoption::signal;
#[cfg(any(test, feature = "test-support"))]
use host::Timings;
#[cfg(test)]
use operations::AHEAD_PUSH_WINDOW;

#[cfg(test)]
mod tests;
