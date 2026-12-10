//! Loopback HTTP handlers for the local agent bus.
//!
//! Mounted as plain axum routes rather than `#[api]` operations on purpose:
//! these endpoints are an internal IPC surface for `droppen mcp-agents`
//! child processes on `127.0.0.1` (blocked from the cloud bridge as `Never` and
//! rejected without an `AgentsGrant`), not a browser-facing REST API, so they
//! deliberately stay out of the public `openapi.json` contract.

mod lifecycle;
mod messaging;
mod pending_answers;
mod resolve;
mod session_start;
mod types;

/// List sessions visible on the local agent bus.
pub const AGENTS_LIST_PATH: &str = "/api/agents";
/// Deliver a cross-session message to another session.
pub const AGENTS_SEND_PATH: &str = "/api/agents/send";
/// Cancel a queued cross-session message before the target session starts it.
pub const AGENTS_QUEUE_CANCEL_PATH: &str = "/api/agents/queue/cancel";
/// Legacy path-addressed transcript read endpoint.
pub const AGENTS_TRANSCRIPT_PATH: &str = "/api/agents/{source}/{id}/transcript";
/// Query-addressed transcript read endpoint supporting `<source>/<id>` and `agentName`.
pub const AGENTS_TRANSCRIPT_QUERY_PATH: &str = "/api/agents/transcript";
/// Spawn a new session under the caller's supervision without escalating permissions.
pub const AGENTS_SESSIONS_PATH: &str = "/api/agents/sessions";
/// Archive an owned session on the local agent bus.
pub const AGENTS_SESSIONS_ARCHIVE_PATH: &str = "/api/agents/sessions/archive";
/// Restore an archived owned session on the local agent bus.
pub const AGENTS_SESSIONS_UNARCHIVE_PATH: &str = "/api/agents/sessions/unarchive";
/// List pending permission prompts and questions across owned sessions.
pub const AGENTS_PENDING_PATH: &str = "/api/agents/pending";
/// Answer a pending tool permission prompt on another owned session.
pub const AGENTS_PERMISSIONS_ANSWER_PATH: &str = "/api/agents/permissions/answer";
/// Answer a pending `AskUserQuestion` on another owned session.
pub const AGENTS_QUESTIONS_ANSWER_PATH: &str = "/api/agents/questions/answer";
/// List the stored logins `start_session` can run a session under (ids and names only).
pub const AGENTS_ACCOUNTS_PATH: &str = "/api/agents/accounts";

/// Maximum body size of one cross-session message or initial prompt in bytes.
const MAX_MESSAGE_BYTES: usize = 16 * 1024;
/// Maximum character length of a custom title or `reportTo` reference.
const MAX_TITLE_CHARS: usize = 200;
/// Maximum character length of a required justification `reason`.
const MAX_REASON_CHARS: usize = 1_000;

#[cfg(test)]
mod tests;
