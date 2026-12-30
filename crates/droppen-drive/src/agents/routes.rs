//! Loopback HTTP handlers for the local agent bus.
//!
//! Mounted as plain axum routes rather than `#[api]` operations on purpose:
//! these endpoints are an internal IPC surface for `droppen mcp-agents`
//! child processes on `127.0.0.1` (blocked from the cloud bridge as `Never` and
//! rejected without an `AgentsGrant`), not a browser-facing REST API, so they
//! deliberately stay out of the public `openapi.json` contract.

pub(crate) mod approvals;
pub(crate) mod deliver;
mod keyed;
mod lifecycle;
mod messaging;
mod pending_answers;
mod resolve;
mod schedules;
mod session_start;
pub(crate) mod start;
mod types;

use super::status;

pub(crate) use keyed::KeyedSends;
pub use lifecycle::{archive_agent_session, unarchive_agent_session};
pub(crate) use lifecycle::{archive_for_schedule, busy_reason, NotYet};
#[cfg(any(test, feature = "test-support"))]
pub(crate) use lifecycle::register_unarchive_task_done_waiter;
pub use messaging::{cancel_agent_queued_message, list_agents, read_agent_transcript, read_agent_transcript_by_target, send_agent_message};
pub use pending_answers::{answer_agent_permission, answer_agent_question, list_pending};
pub use schedules::{
    create_agent_schedule, delete_agent_schedule, list_agent_schedule_runs, list_agent_schedules, run_agent_schedule, update_agent_schedule,
};
pub use session_start::{list_agent_accounts, start_agent_session};
pub use types::{
    AgentAccountEntry, AgentLiveState, AgentPeer, AgentQueuedMessage, AgentTranscriptItem, AnswerAgentPermissionBody, AnswerAgentPermissionResponse,
    AnswerAgentQuestionBody, AnswerAgentQuestionResponse, ArchiveAgentSessionBody, ArchiveAgentSessionResponse, CancelQueuedMessageBody,
    CancelQueuedMessageResponse, ListAgentAccountsResponse, ListAgentsQuery, ListAgentsResponse, ListPendingQuery, ListPendingResponse,
    PendingAgentPermission, PendingAgentQuestion, QueuePosition, ReadAgentTranscriptByTargetQuery, ReadAgentTranscriptQuery,
    ReadAgentTranscriptResponse, SendAgentMessageBody, SendAgentMessageResponse, SendDeliveryMode, SendDeliveryStatus, StartAgentSessionBody,
    StartAgentSessionResponse, StartPermissionSource, UnarchiveAgentSessionBody, UnarchiveAgentSessionResponse,
};

pub(super) use resolve::{
    bus_send_options, can_receive, is_chat, is_driven_readable_session, is_driven_readable_summary, resolve_target, validate_caller, AgentRequestCtx,
    ResolvedTarget,
};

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
/// List (`GET`) or create (`POST`) schedules; below it `/{id}` to change or
/// delete one, `/{id}/runs` for its runs and `/{id}/run` to run it now.
pub const AGENTS_SCHEDULES_PATH: &str = "/api/agents/schedules";

/// Maximum body size of one cross-session message or initial prompt in bytes.
const MAX_MESSAGE_BYTES: usize = 16 * 1024;
/// Maximum character length of a custom title or `reportTo` reference.
const MAX_TITLE_CHARS: usize = 200;
/// Maximum character length of a required justification `reason`.
const MAX_REASON_CHARS: usize = 1_000;

#[cfg(test)]
use std::path::Path;
#[cfg(test)]
use std::time::{Duration, Instant};

#[cfg(test)]
use gotcha::axum::http::StatusCode;
#[cfg(test)]
use gotcha::State;

#[cfg(test)]
use droppen_accounts::rest::iso_ms;
#[cfg(test)]
use droppen_accounts::store::AccountProvider;
#[cfg(test)]
use droppen_http::error::ApiError;
#[cfg(test)]
use droppen_http::extract::{ApiJson, ApiPath, ApiQuery};
#[cfg(test)]
use droppen_instance::paths::Paths;
#[cfg(test)]
use droppen_provider::AccountChoice;
#[cfg(test)]
use droppen_sessions::{chats_cwd, SessionScope, SessionStatus, SessionSummary, Source};

#[cfg(test)]
use crate::feed;
#[cfg(test)]
use crate::routes::DriveState;

#[cfg(test)]
use super::store::{self, AgentAccount, AgentSessionMeta};
#[cfg(test)]
use super::token::AgentsCaller;
#[cfg(test)]
use lifecycle::register_archive_task_done_waiter;
#[cfg(test)]
use resolve::{account_pick, AccountPick};

#[cfg(test)]
mod tests;
