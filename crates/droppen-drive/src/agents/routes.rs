//! Loopback HTTP handlers for the local agent bus.
//!
//! Mounted as plain axum routes rather than `#[api]` operations on purpose:
//! these endpoints are an internal IPC surface for `droppen mcp-agents`
//! child processes on `127.0.0.1` (blocked from the cloud bridge as `Never` and
//! rejected without an `AgentsGrant`), not a browser-facing REST API, so they
//! deliberately stay out of the public `openapi.json` contract.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::time::{Duration, Instant};

use gotcha::axum::http::StatusCode;
use gotcha::{Json, State};
use serde::{Deserialize, Serialize};

use droppen_accounts::rest::iso_ms;
use droppen_accounts::store::AccountProvider;
use droppen_base::time::iso8601;
use droppen_http::error::ApiError;
use droppen_http::extract::{ApiJson, ApiPath, ApiQuery};
use droppen_http::openapi_ext::double_option;
use droppen_instance::paths::Paths;
use droppen_provider::permissions::{self, Stored as StoredPermission};
use droppen_provider::questions::{self, Answer, Stored as StoredQuestion};
use droppen_provider::receipts::Kind;
use droppen_provider::{
    AccountChoice, AnswerOutcome, PermissionOutcome, PermissionReply, QueueAt, QueueOutcome, Reply, SendOptions,
};
use droppen_sessions::attention::seen::key_of;
use droppen_sessions::delivery::{
    PermissionOption, PermissionOptionKind, PermissionState, QuestionState, SessionPermission, SessionQuestion,
};
use droppen_sessions::util::{ItemKind, QuestionEntry, Role};
use droppen_sessions::{
    chats_cwd, file_signature, ScopeFilter, SessionActivity, SessionScope, SessionStatus, SessionSummary, Source,
};

use crate::feed;
use crate::idempotent::{self, Begun, Key};
use crate::routes::{
    already_settled, from_answer, permission_already_settled, spawn_refusal, to_answer, validate_flags, AnswerValue,
    DriveState,
};

use super::bus::{wrap_cross_session_message, wrap_initial_agent_prompt, ThrottleError};
use super::store::{self, AgentAccount, AgentSessionMeta, LOCAL_ACCOUNT};
use super::token::AgentsCaller;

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
/// Maximum character length of an `idempotencyKey`.
const MAX_IDEMPOTENCY_KEY_CHARS: usize = 128;
/// Default and ceiling for `list_agents`.
const DEFAULT_LIST_LIMIT: usize = 50;
const MAX_LIST_LIMIT: usize = 200;
/// Default and ceiling for `read_session`.
const DEFAULT_TRANSCRIPT_LIMIT: usize = 10;
const MAX_TRANSCRIPT_LIMIT: usize = 30;
/// Per-item character cap in `read_session`.
const MAX_ITEM_CHARS: usize = 2_000;
/// Overall response text budget in `read_session`.
const MAX_TRANSCRIPT_BYTES: usize = 16 * 1024;

#[cfg(not(test))]
const AGENT_NAME_POLL_ATTEMPTS: usize = 15;
#[cfg(not(test))]
const AGENT_NAME_POLL_STEP: Duration = Duration::from_millis(100);
#[cfg(test)]
const AGENT_NAME_POLL_ATTEMPTS: usize = 2;
#[cfg(test)]
const AGENT_NAME_POLL_STEP: Duration = Duration::from_millis(5);

/// High-level live state reported on each `AgentPeer` row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentLiveState {
    /// Actively executing or holding queued turns.
    Running,
    /// Blocked waiting on a tool permission approval.
    WaitingPermission,
    /// Blocked waiting on an `AskUserQuestion` answer.
    WaitingQuestion,
    /// Between turns, waiting for user or peer input.
    Waiting,
    /// No active turn or pending prompt.
    Idle,
}

/// Query parameters for `GET /api/agents`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListAgentsQuery {
    /// Optional working directory prefix filter.
    pub cwd: Option<String>,
    /// Optional provider source filter (`claude`, `codex`, `acp`).
    pub source: Option<Source>,
    /// Only return currently active/running sessions.
    pub active_only: Option<bool>,
    /// Only return sessions waiting on a pending permission or question (or not waiting, if `false`).
    pub needs_user: Option<bool>,
    /// Optional filter by spawning session ref (`<source>/<id>`, or `"self"` for the caller).
    pub created_by: Option<String>,
    /// Optional ISO-8601 / RFC-3339 lower bound on `updatedAt`.
    pub updated_since: Option<String>,
    /// Optional fine-grained activity filter (`working`, `queued`, `background`, `idle`).
    pub activity: Option<SessionActivity>,
    /// Include non-chat external sessions (read-only; default `false`).
    pub include_external: Option<bool>,
    /// Include archived sessions (default `false`).
    pub include_archived: Option<bool>,
    /// Pagination offset (default 0).
    pub offset: Option<usize>,
    /// Maximum number of peers returned (default 50, max 200).
    pub limit: Option<usize>,
}

/// Summary of one session on the local agent bus.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentPeer {
    /// Canonical address (`<source>/<id>`).
    #[serde(rename = "ref")]
    pub peer_ref: String,
    /// Provider source.
    pub source: Source,
    /// Session id.
    pub id: String,
    /// Ownership scope (`owned` or `external`).
    pub scope: SessionScope,
    /// Configured ACP agent id when `source == acp`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acp_agent: Option<String>,
    /// Claude Code CLI peer name (`@name`) while running, if present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    /// Session title.
    pub title: String,
    /// Working directory, if known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Git branch recorded for the session, if known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
    /// Live session status.
    pub status: SessionStatus,
    /// Fine-grained activity (`working` / `queued` / `background` / `idle`).
    pub activity: SessionActivity,
    /// Consolidated live state (`running`, `waiting_permission`, `waiting_question`, `waiting`, `idle`).
    pub state: AgentLiveState,
    /// Whether the session has at least one pending tool permission prompt.
    pub pending_permission: bool,
    /// Whether the session has at least one pending `AskUserQuestion`.
    pub pending_question: bool,
    /// Convenience flag: `pending_permission || pending_question`.
    pub needs_user: bool,
    /// ISO-8601 timestamp of the oldest pending permission or question, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waiting_since: Option<String>,
    /// Spawning session ref (`<source>/<id>`), when started via `start_session`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
    /// Designated reporting target ref (`<source>/<id>`), when started via `start_session`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report_to: Option<String>,
    /// Whether this session can currently accept a cross-session message.
    pub can_receive: bool,
    /// Whether this session is currently archived (present only when `includeArchived` is true).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
    /// Last updated timestamp (ISO-8601).
    pub updated_at: String,
}

/// Response of `GET /api/agents`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListAgentsResponse {
    /// The calling session's own descriptor.
    #[serde(rename = "self")]
    pub caller: AgentPeer,
    /// Paginated peer sessions on this Droppen instance.
    pub agents: Vec<AgentPeer>,
    /// Total matching peer count before pagination.
    pub total: usize,
    /// Applied pagination offset.
    pub offset: usize,
    /// Applied pagination page size.
    pub limit: usize,
    /// Whether more matching sessions exist past `offset + agents.len()`.
    pub has_more: bool,
}

/// How `send_message` should deliver a message when the target session is busy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SendDeliveryMode {
    /// Default: deliver immediately if idle, otherwise wait in the target's
    /// queue, at its tail unless `queuePosition` says `head`.
    #[default]
    Queue,
    /// Deliver immediately if idle; if queued behind an in-flight turn, ask the
    /// provider to steer it ahead of the turn in flight (falls back to `queued`
    /// with `steerNote` when the provider refuses mid-turn steering, e.g. ACP).
    /// Until then, and when refused, it waits at the head of the queue unless
    /// `queuePosition` says `tail`.
    Steer,
    /// Stop the turn in flight and run this message next: it goes to the head
    /// of the queue (unless `queuePosition` says `tail`) in the same step of
    /// the target's driver that stops the turn, so neither a stale queued
    /// message nor the turn ending by itself can get in between.
    Interrupt,
}

impl SendDeliveryMode {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Queue => "queue",
            Self::Steer => "steer",
            Self::Interrupt => "interrupt",
        }
    }

    /// Which end of the queue a message waits at when the sender names none.
    ///
    /// `queue` keeps the order messages were sent in. `steer` and `interrupt`
    /// both say the message is about the work in flight, which a backlog
    /// written before it may have been superseded by: behind that backlog it
    /// would run last, after the very instructions it replaces.
    const fn default_queue_position(self) -> QueuePosition {
        match self {
            Self::Queue => QueuePosition::Tail,
            Self::Steer | Self::Interrupt => QueuePosition::Head,
        }
    }
}

/// Which end of the target's queue `send_message` puts a message that has to wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueuePosition {
    /// Ahead of every message still waiting: the next one the session takes.
    /// Behind what its CLI already has (a steered message). While the target's
    /// process is still starting, that includes the message it is starting
    /// for, if the CLI does not have it yet.
    Head,
    /// Behind every message already waiting.
    Tail,
}

impl QueuePosition {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Head => "head",
            Self::Tail => "tail",
        }
    }
}

impl From<QueuePosition> for QueueAt {
    fn from(position: QueuePosition) -> Self {
        match position {
            QueuePosition::Head => QueueAt::Head,
            QueuePosition::Tail => QueueAt::Tail,
        }
    }
}

/// Effective delivery outcome reported by `POST /api/agents/send`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SendDeliveryStatus {
    /// Delivered directly to the session with no queue wait.
    Delivered,
    /// Queued behind an in-flight turn and steered ahead of it into the running CLI.
    Steered,
    /// Waiting in the target session's queue behind an in-flight turn.
    Queued,
}

impl SendDeliveryStatus {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Delivered => "delivered",
            Self::Steered => "steered",
            Self::Queued => "queued",
        }
    }
}

/// Request body of `POST /api/agents/send`.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SendAgentMessageBody {
    /// Target `<source>/<id>` ref or unique Claude `@agentName`.
    pub target: String,
    /// Plain-text message to deliver.
    pub message: String,
    /// Delivery mode when the target session is busy (`queue`, `steer`, or `interrupt`).
    #[serde(default)]
    pub delivery: SendDeliveryMode,
    /// Which end of the target's queue the message waits at if it has to:
    /// `head` or `tail`. Absent: `tail` for `queue`, `head` for `steer` and
    /// `interrupt` ([`SendDeliveryMode::default_queue_position`]).
    #[serde(default)]
    pub queue_position: Option<QueuePosition>,
    /// Optional explanation recorded in the audit log (recommended for `steer` and `interrupt`).
    #[serde(default)]
    pub reason: Option<String>,
}

/// Response of `POST /api/agents/send`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SendAgentMessageResponse {
    /// Always `true` on HTTP 200.
    pub accepted: bool,
    /// Whether the message is still waiting in the target's queue (`deliveryStatus == queued`).
    pub queued: bool,
    /// Effective delivery status (`delivered`, `steered`, or `queued`).
    pub delivery_status: SendDeliveryStatus,
    /// Queue identifier assigned to this message (pass to `cancel_queued_message` while queued).
    pub qid: String,
    /// 1-based position where it landed in the target's queue when
    /// `deliveryStatus == queued`, in `read_session`'s `queuedMessages` order:
    /// `queuePosition - 1` messages are ahead of it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue_position: Option<usize>,
    /// Which end of the queue it went to when `deliveryStatus == queued`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue_end: Option<QueuePosition>,
    /// Whether the turn in flight was stopped for this message (`delivery == interrupt`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub interrupted: bool,
    /// Explanation when `delivery == steer` was refused by the provider and left queued.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steer_note: Option<String>,
    /// Resolved target `<source>/<id>` ref.
    pub target: String,
    /// Consecutive cross-session hop count stamped on this delivery: a record
    /// of how long the chain of agent messages has run, never a limit.
    pub hop: u32,
}

/// One queued message waiting on a target session, surfaced by `read_session`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentQueuedMessage {
    /// Queue identifier (pass to `cancel_queued_message` while `steered == false`).
    pub qid: String,
    /// 1-based position in the queue, in the order the session takes them:
    /// steered messages first, then the rest (oldest first, unless one was
    /// sent to the head).
    pub position: usize,
    /// Preview of the queued prompt text.
    pub text: String,
    /// Whether the message was already steered into the running CLI and can no longer be cancelled.
    pub steered: bool,
}

/// Request body of `POST /api/agents/sessions/archive`.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveAgentSessionBody {
    /// Target `<source>/<id>` ref or unique Claude `agentName` / `@agentName`.
    pub target: String,
    /// Required explanation recorded in the audit log (1..=1000 chars).
    pub reason: String,
    /// When `true`, interrupt an active turn and clear queued messages before archiving.
    #[serde(default)]
    pub force: bool,
}

/// Response of `POST /api/agents/sessions/archive`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveAgentSessionResponse {
    /// Always `true` on HTTP 200.
    pub archived: bool,
    /// Resolved target `<source>/<id>` ref.
    pub target: String,
    /// Whether `force` was requested.
    pub force: bool,
    /// Whether an in-flight turn was interrupted before archiving.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub interrupted: bool,
    /// Session-only scheduled tasks cancelled when the resident exited on archive.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cancelled_scheduled_tasks: Vec<String>,
    /// Non-MCP child processes (`"pid N: <name>"`) confirmed stopped when the
    /// resident exited on archive.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub terminated_children: Vec<String>,
    /// Non-MCP child processes (`"pid N: <name>"`) still running after the
    /// resident exited and `SIGTERM` grace elapsed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub surviving_children: Vec<String>,
    /// Main resident process (`"pid N: <name>"`, basename only) force-killed
    /// with `SIGKILL` on explicit archive after ignoring `SIGTERM` during idle
    /// retirement (`TimedOut` exception only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub force_killed: Option<String>,
}

/// Request body of `POST /api/agents/sessions/unarchive`.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnarchiveAgentSessionBody {
    /// Target `<source>/<id>` ref or unique Claude `agentName` / `@agentName` of an archived owned session.
    pub target: String,
    /// Optional explanation recorded in the audit log (max 1000 chars).
    #[serde(default)]
    pub reason: Option<String>,
}

/// Response of `POST /api/agents/sessions/unarchive`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnarchiveAgentSessionResponse {
    /// Always `true` on HTTP 200.
    pub unarchived: bool,
    /// Resolved target `<source>/<id>` ref.
    pub target: String,
}

/// Request body of `POST /api/agents/queue/cancel`.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelQueuedMessageBody {
    /// Target `<source>/<id>` ref or unique Claude `agentName` / `@agentName`.
    pub target: String,
    /// Queue identifier returned by `send_message` or `read_session`.
    pub qid: String,
    /// Optional explanation recorded in the audit log.
    #[serde(default)]
    pub reason: Option<String>,
}

/// Response of `POST /api/agents/queue/cancel`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelQueuedMessageResponse {
    /// Always `true` on HTTP 200.
    pub cancelled: bool,
    /// Resolved target `<source>/<id>` ref.
    pub target: String,
    /// Queue identifier that was removed.
    pub qid: String,
}

/// Query parameters for `GET /api/agents/{source}/{id}/transcript`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadAgentTranscriptQuery {
    /// Maximum number of recent items to return (default 10, max 30).
    pub limit: Option<usize>,
    /// Include compact tool-use summaries (`toolName` + one-line `text`).
    pub include_tools: Option<bool>,
}

/// Query parameters for `GET /api/agents/transcript`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadAgentTranscriptByTargetQuery {
    /// Target `<source>/<id>` ref or unique `agentName` / `@agentName`.
    pub target: String,
    /// Maximum number of recent items to return (default 10, max 30).
    pub limit: Option<usize>,
    /// Include compact tool-use summaries (`toolName` + one-line `text`).
    pub include_tools: Option<bool>,
}

/// One trimmed transcript item returned by `read_session`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentTranscriptItem {
    /// Role (`user`, `assistant`, `system`).
    pub role: Role,
    /// Item kind (`text`, `tool_use`, `compact`, `command`).
    pub kind: ItemKind,
    /// Trimmed text body or tool summary.
    pub text: String,
    /// Tool name when `kind == tool_use`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    /// Whether the item represents an error.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub is_error: bool,
    /// ISO-8601 timestamp when available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
}

/// Response of `GET /api/agents/transcript` and `GET /api/agents/{source}/{id}/transcript`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadAgentTranscriptResponse {
    /// Target `<source>/<id>` ref.
    pub target: String,
    /// Provider source.
    pub source: Source,
    /// Session id.
    pub id: String,
    /// Ownership scope (`owned` or `external`).
    pub scope: SessionScope,
    /// Claude CLI peer name (`@name`), if known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    /// Session title.
    pub title: String,
    /// Working directory, if known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Git branch, if known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
    /// Live status.
    pub status: SessionStatus,
    /// Fine-grained activity.
    pub activity: SessionActivity,
    /// Spawning session ref, when created via `start_session`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
    /// Designated reporting ref, when created via `start_session`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report_to: Option<String>,
    /// Whether the session is blocked waiting on a permission approval.
    pub pending_permission: bool,
    /// Whether the session is blocked waiting on a question answer.
    pub pending_question: bool,
    /// Count of currently pending permission prompts on this session.
    pub pending_permission_count: usize,
    /// Count of currently pending questions on this session.
    pub pending_question_count: usize,
    /// Queued messages currently waiting on this session's resident process.
    #[serde(default)]
    pub queued_messages: Vec<AgentQueuedMessage>,
    /// Recent trimmed transcript items in chronological order.
    pub items: Vec<AgentTranscriptItem>,
}

/// How the effective permission mode of a `start_session` launch was chosen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartPermissionSource {
    /// Caller explicitly passed `permission` in the `start_session` request.
    Explicit,
    /// Caller omitted `permission`; the server applied the provider's safe default (`auto` or closest non-dangerous auto mode).
    #[default]
    Default,
}

impl StartPermissionSource {
    /// Canonical lowercase representation stored in audit logs and provenance envelopes.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Explicit => "explicit",
            Self::Default => "default",
        }
    }

    fn from_meta(raw: Option<&str>, fallback_explicit: bool) -> Self {
        match raw {
            Some("explicit") => Self::Explicit,
            Some("default") => Self::Default,
            _ if fallback_explicit => Self::Explicit,
            _ => Self::Default,
        }
    }
}

/// Request body of `POST /api/agents/sessions`.
///
/// Mirrors Droppen's "New Session" UI options (`source`, `acpAgent`, `cwd`,
/// `title`, `model`, `effort`, `permission`, `initialPrompt`). Omitted
/// `model`/`effort` inherit the UI's stored composer defaults for CLI sources;
/// an ACP agent takes only what it offers, refusing anything else with what it
/// does, and runs on its own defaults for what is omitted. Omitted
/// `permission` defaults to the provider's safe `auto` mode (never inheriting
/// UI defaults, dangerous or otherwise).
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartAgentSessionBody {
    /// Working directory for the new session (must be an existing directory inside home, not `chats_cwd`).
    pub cwd: String,
    /// Initial prompt wrapped in `<cross-session-message>` provenance (1..=16 KiB).
    pub initial_prompt: String,
    /// Provider source (`claude`, `codex`, `acp`). Defaults to `claude`.
    #[serde(default, alias = "provider")]
    pub source: Option<Source>,
    /// Configured ACP agent id; required when `source == acp`, refused otherwise.
    #[serde(default)]
    pub acp_agent: Option<String>,
    /// Optional display title (<= 200 characters).
    #[serde(default)]
    pub title: Option<String>,
    /// Optional model id (validated against the provider's model rule, and an
    /// ACP agent's against the models it offers; defaults to UI composer
    /// default for a CLI source, to the agent's own for an ACP agent).
    #[serde(default)]
    pub model: Option<String>,
    /// Optional reasoning effort (validated against flag rules, and an ACP
    /// agent's against the efforts its model takes; defaults to UI composer
    /// default for a CLI source, to the rung the model starts on for an ACP
    /// agent).
    #[serde(default)]
    pub effort: Option<String>,
    /// Optional permission/sandbox mode (validated against flag rules, dangerous modes allowed when passed explicitly; defaults to the provider's non-dangerous `auto` mode when omitted).
    #[serde(default, alias = "permissionMode")]
    pub permission: Option<String>,
    /// Optional login to run under, as New Session's account picker sends
    /// `accountId`: a stored account's id (or its name, while exactly one
    /// account of the CLI has it), `null` or `"local"` for the CLI's own login.
    /// Absent starts where New Session does with nothing picked: the default
    /// account (moved off a rest), else the local login, or an account in the
    /// rotation pool standing in while the local login is signed out. Claude
    /// and Codex only.
    #[serde(
        default,
        alias = "profile",
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub account: Option<Option<String>>,
    /// Optional session ref this session should report back to (defaults to caller ref).
    #[serde(default)]
    pub report_to: Option<String>,
    /// Optional idempotency key to prevent duplicate launches on retry.
    #[serde(default)]
    pub idempotency_key: Option<String>,
    /// Whether Droppen sends the `reportTo` automatic status receipts for this
    /// session (default `true`; see `agents::status`). `reportTo` may name any
    /// owned session, the same reach `send_message` has.
    #[serde(default)]
    pub status_receipts: Option<bool>,
}

/// Response of `POST /api/agents/sessions`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartAgentSessionResponse {
    /// Canonical address (`<source>/<id>`) of the newly spawned session.
    #[serde(rename = "ref")]
    pub session_ref: String,
    /// Provider source.
    pub source: Source,
    /// Newly created session id.
    pub id: String,
    /// Claude CLI peer name (`@name`), if already registered within the bounded poll window.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    /// Session display title.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Resolved working directory.
    pub cwd: String,
    /// Git branch, if discovered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
    /// The login the session was started under (`id: null` is the CLI's own);
    /// absent for an ACP agent, which runs on its own configuration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<AgentAccount>,
    /// The model the session runs on: an ACP session's own once its first
    /// message set it, else the one picked, else the default it was started
    /// with (an ACP agent's own); absent when its CLI picks one it does not
    /// name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The reasoning effort the session runs at, as `model` says it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Whether `model` and `effort` are both what the session itself
    /// reported: an ACP session once its first message set them, a Codex
    /// session's first turn. Otherwise they are, at least in part, what it was
    /// started with — picked, or its CLI's, account's or agent's default —
    /// which the session may yet refuse, or an agent move away from.
    #[serde(default)]
    pub choice_confirmed: bool,
    /// Whether `model`, at least, is what the session itself reported: also a
    /// Claude Code process naming its model, which says nothing of its effort
    /// (that is the one it was started with, else its account's; `null`, the
    /// CLI's own, or none for a model that takes none).
    #[serde(default)]
    pub model_confirmed: bool,
    /// Effective permission/sandbox mode passed at launch, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission: Option<String>,
    /// Whether `permission` was explicitly passed (`explicit`) or defaulted (`default`).
    #[serde(default)]
    pub permission_source: StartPermissionSource,
    /// Calling session ref recorded as creator.
    pub created_by: String,
    /// Designated reporting target ref.
    pub report_to: String,
    /// `true` when this response is an idempotent replay of an earlier call.
    #[serde(default)]
    pub duplicate: bool,
}

/// One stored login `start_session` can run a session under.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentAccountEntry {
    /// Account id, to pass as `start_session`'s `account`.
    pub id: String,
    /// The account's label, which `account` also takes while it is unique.
    pub name: String,
    /// The CLI it logs in (`claude` or `codex`).
    pub provider: AccountProvider,
}

/// Response of `GET /api/agents/accounts`: names, never a credential.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListAgentAccountsResponse {
    /// Every stored account, in the order the settings page lists them.
    pub accounts: Vec<AgentAccountEntry>,
    /// Per CLI (`claude`, `codex`): the login a `start_session` that names
    /// neither an account nor a model (so runs New Session's default model)
    /// starts on right now.
    pub defaults: BTreeMap<String, AgentAccount>,
}

/// Query parameters for `GET /api/agents/pending`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListPendingQuery {
    /// Optional target filter (`<source>/<id>` or unique `agentName` / `@agentName`).
    pub target: Option<String>,
    /// Optional working directory prefix filter.
    pub cwd: Option<String>,
}

/// One pending tool permission prompt returned by `GET /api/agents/pending`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingAgentPermission {
    /// Session canonical ref (`<source>/<id>`).
    #[serde(rename = "ref")]
    pub session_ref: String,
    /// Provider source.
    pub source: Source,
    /// Session id.
    pub id: String,
    /// Claude CLI peer name, if present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    /// Owning session's title.
    pub session_title: String,
    /// Owning session's working directory, if known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// `true` if this prompt belongs to the calling session itself (cannot be self-answered).
    pub is_self: bool,
    /// ISO-8601 timestamp when the prompt opened.
    pub waiting_since: String,
    /// Permission request id to pass to `answer_permission`.
    pub request_id: String,
    /// Tool name or kind (`Bash`, `Write`, `shell`, …).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    /// Short summary of the requested action.
    pub title: String,
    /// Optional reason provided by the requesting agent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Redacted preview of the tool input / command.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<String>,
    /// Choices offered by the agent.
    pub options: Vec<PermissionOption>,
}

/// One pending `AskUserQuestion` returned by `GET /api/agents/pending`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingAgentQuestion {
    /// Session canonical ref (`<source>/<id>`).
    #[serde(rename = "ref")]
    pub session_ref: String,
    /// Provider source.
    pub source: Source,
    /// Session id.
    pub id: String,
    /// Claude CLI peer name, if present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    /// Owning session's title.
    pub title: String,
    /// Owning session's working directory, if known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// `true` if this question belongs to the calling session itself (cannot be self-answered).
    pub is_self: bool,
    /// ISO-8601 timestamp when the question opened.
    pub waiting_since: String,
    /// Question request id to pass to `answer_question`.
    pub request_id: String,
    /// Structured questions and options asked by the agent.
    pub questions: Vec<QuestionEntry>,
}

/// Response of `GET /api/agents/pending`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListPendingResponse {
    /// Pending tool permission prompts across owned sessions, oldest first.
    pub permissions: Vec<PendingAgentPermission>,
    /// Pending questions across owned sessions, oldest first.
    pub questions: Vec<PendingAgentQuestion>,
    /// Total count (`permissions.len() + questions.len()`).
    pub total: usize,
}

/// Request body of `POST /api/agents/permissions/answer`.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnswerAgentPermissionBody {
    /// Target session `<source>/<id>` ref or unique `agentName` / `@agentName`.
    pub target: String,
    /// Permission prompt request id from `list_pending`.
    pub request_id: String,
    /// Convenience decision: `"allow"` (maps to `allow_once`) or `"deny"` (maps to `reject_once` / cancel).
    #[serde(default)]
    pub decision: Option<String>,
    /// Optional explicit option id; still strictly limited to `allow_once` or `reject_once`.
    #[serde(default)]
    pub option_id: Option<String>,
    /// Required justification for the decision (non-empty, <= 1000 chars).
    pub reason: String,
}

/// Response of `POST /api/agents/permissions/answer`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnswerAgentPermissionResponse {
    /// Resolved target session `<source>/<id>` ref.
    pub target: String,
    /// Settled permission prompt record.
    pub permission: SessionPermission,
    /// Attribution stamped into `answeredBy`.
    pub answered_by: String,
}

/// Request body of `POST /api/agents/questions/answer`.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnswerAgentQuestionBody {
    /// Target session `<source>/<id>` ref or unique `agentName` / `@agentName`.
    pub target: String,
    /// Question request id from `list_pending`.
    pub request_id: String,
    /// Exact question text -> selected choice(s).
    #[serde(default)]
    pub answers: Option<HashMap<String, AnswerValue>>,
    /// Exact question text -> optional note beside the choice.
    #[serde(default)]
    pub notes: Option<HashMap<String, String>>,
    /// Free-text response, with or instead of structured choices.
    #[serde(default)]
    pub response: Option<String>,
    /// Required justification for answering on behalf of the user (non-empty, <= 1000 chars).
    pub reason: String,
}

/// Response of `POST /api/agents/questions/answer`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnswerAgentQuestionResponse {
    /// Resolved target session `<source>/<id>` ref.
    pub target: String,
    /// Settled question record.
    pub question: SessionQuestion,
    /// Attribution stamped into `answeredBy`.
    pub answered_by: String,
}

// ------------------------------------------------------------------ helpers

fn is_chat_path(paths: &Paths, candidate: &Path) -> bool {
    let chat_dir = chats_cwd(paths);
    if candidate == chat_dir {
        return true;
    }
    match (std::fs::canonicalize(candidate), std::fs::canonicalize(&chat_dir)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

pub(super) fn is_chat(paths: &Paths, summary: &SessionSummary) -> bool {
    summary.cwd.0.as_deref().map(Path::new).is_some_and(|p| is_chat_path(paths, p))
}

pub(super) fn can_receive(drive: &crate::Drive, summary: &SessionSummary) -> bool {
    if summary.scope != SessionScope::Owned || is_chat(&drive.paths, summary) {
        return false;
    }
    drive.providers.send_block(summary).is_none()
}

struct PendingIndex {
    perms: HashMap<String, i64>,
    questions: HashMap<String, i64>,
}

impl PendingIndex {
    fn from_stores(perms: &[StoredPermission], questions: &[StoredQuestion]) -> Self {
        let mut perm_map = HashMap::new();
        for p in perms {
            perm_map
                .entry(p.session_id.clone())
                .and_modify(|ms: &mut i64| *ms = (*ms).min(p.created_ms))
                .or_insert(p.created_ms);
        }
        let mut q_map = HashMap::new();
        for q in questions {
            q_map
                .entry(q.session_id.clone())
                .and_modify(|ms: &mut i64| *ms = (*ms).min(q.created_ms))
                .or_insert(q.created_ms);
        }
        Self {
            perms: perm_map,
            questions: q_map,
        }
    }

    fn for_session(&self, drive: &crate::Drive, source: Source, id: &str) -> (bool, bool, Option<i64>) {
        let caps = drive.providers.capabilities(source);
        let perm_ms = caps.permissions.then(|| self.perms.get(id).copied()).flatten();
        let q_ms = caps.questions.then(|| self.questions.get(id).copied()).flatten();
        let waiting_ms = match (perm_ms, q_ms) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        (perm_ms.is_some(), q_ms.is_some(), waiting_ms)
    }
}

fn live_state(status: SessionStatus, pending_permission: bool, pending_question: bool) -> AgentLiveState {
    if pending_permission {
        AgentLiveState::WaitingPermission
    } else if pending_question {
        AgentLiveState::WaitingQuestion
    } else {
        match status {
            SessionStatus::Running => AgentLiveState::Running,
            SessionStatus::Waiting => AgentLiveState::Waiting,
            SessionStatus::Idle => AgentLiveState::Idle,
        }
    }
}

/// What a cross-session message asks of the session it goes to.
///
/// No setting of its own: an unset one is "as it runs", which a running
/// process keeps through any replacement. What it does carry is the session's
/// own composer picks, for a provider that has no process to deliver to and
/// would otherwise start its CLI under the CLI's defaults
/// ([`SendOptions::picks`]). Only the session's own: the source default is the
/// latest pick from *some* session, and handing that to one that never chose
/// it is how a bypass picked in one session reached every other (#563).
///
/// None of this answers anything: delivering a message never routes through
/// `answer_question`, so it can never approve a tool permission or answer a
/// question meant for a person.
pub(super) async fn bus_send_options(
    drive: &crate::Drive,
    source: Source,
    id: &str,
    file_path: Option<&Path>,
) -> SendOptions {
    let picks = drive.cold_picks_for(source, id, file_path, false).await;
    SendOptions {
        picks,
        ..SendOptions::default()
    }
}

fn observe_owned_names(
    drive: &crate::Drive,
    sessions: &[&SessionSummary],
    all_meta: &HashMap<String, AgentSessionMeta>,
) {
    for summary in sessions {
        if summary.scope == SessionScope::Owned
            && drive.providers.has_resident(summary.source, &summary.id)
        {
            if let Some(name) = summary.agent_name.as_deref() {
                let k = key_of(summary.source, &summary.id);
                let seed = all_meta.get(&k).and_then(|m| m.agent_name.as_deref());
                droppen_sessions::agent_names::observe_with_seed(
                    &drive.paths,
                    summary.source,
                    &summary.id,
                    name,
                    seed,
                );
            }
        }
    }
}

fn preferred_agent_name(
    summary: Option<&SessionSummary>,
    meta: Option<&AgentSessionMeta>,
    stored: Option<&droppen_sessions::agent_names::StoredAgentNames>,
) -> Option<String> {
    stored
        .and_then(|names| names.primary())
        .map(str::to_owned)
        .or_else(|| meta.and_then(|m| m.agent_name.clone()).filter(|n| !n.is_empty()))
        .or_else(|| summary.and_then(|s| s.agent_name.clone()).filter(|n| !n.is_empty()))
}

fn to_peer(
    drive: &crate::Drive,
    summary: &SessionSummary,
    pending: &PendingIndex,
    meta: Option<&AgentSessionMeta>,
    stored_names: Option<&droppen_sessions::agent_names::StoredAgentNames>,
) -> (AgentPeer, Option<i64>) {
    let (pending_permission, pending_question, waiting_ms) = pending.for_session(drive, summary.source, &summary.id);
    let needs_user = pending_permission || pending_question;
    let state = live_state(summary.status, pending_permission, pending_question);
    let peer = AgentPeer {
        peer_ref: key_of(summary.source, &summary.id),
        source: summary.source,
        id: summary.id.clone(),
        scope: summary.scope,
        acp_agent: summary.acp_agent.clone(),
        agent_name: preferred_agent_name(Some(summary), meta, stored_names),
        title: summary.title.clone(),
        cwd: summary.cwd.0.clone().or_else(|| meta.and_then(|m| m.cwd.clone())),
        git_branch: summary.git_branch.0.clone(),
        status: summary.status,
        activity: summary.activity,
        state,
        pending_permission,
        pending_question,
        needs_user,
        waiting_since: waiting_ms.map(iso_ms),
        created_by: meta.map(|m| m.created_by.clone()),
        report_to: meta.map(|m| m.report_to.clone()),
        can_receive: can_receive(drive, summary),
        archived: false,
        updated_at: summary.updated_at.clone(),
    };
    (peer, waiting_ms)
}

fn to_archived_peer(
    summary: &SessionSummary,
    meta: Option<&AgentSessionMeta>,
    stored_names: Option<&droppen_sessions::agent_names::StoredAgentNames>,
) -> (AgentPeer, Option<i64>) {
    let peer = AgentPeer {
        peer_ref: key_of(summary.source, &summary.id),
        source: summary.source,
        id: summary.id.clone(),
        scope: summary.scope,
        acp_agent: summary.acp_agent.clone(),
        agent_name: preferred_agent_name(Some(summary), meta, stored_names),
        title: summary.title.clone(),
        cwd: summary.cwd.0.clone().or_else(|| meta.and_then(|m| m.cwd.clone())),
        git_branch: summary.git_branch.0.clone(),
        status: SessionStatus::Idle,
        activity: SessionActivity::Idle,
        state: AgentLiveState::Idle,
        pending_permission: false,
        pending_question: false,
        needs_user: false,
        waiting_since: None,
        created_by: meta.map(|m| m.created_by.clone()),
        report_to: meta.map(|m| m.report_to.clone()),
        can_receive: false,
        archived: true,
        updated_at: summary.updated_at.clone(),
    };
    (peer, None)
}

fn fallback_self_peer(
    drive: &crate::Drive,
    caller: &AgentsCaller,
    pending: &PendingIndex,
    meta: Option<&AgentSessionMeta>,
    stored_names: Option<&droppen_sessions::agent_names::StoredAgentNames>,
) -> AgentPeer {
    let (pending_permission, pending_question, waiting_ms) = pending.for_session(drive, caller.source(), caller.id());
    let needs_user = pending_permission || pending_question;
    let status = SessionStatus::Running;
    AgentPeer {
        peer_ref: caller.key(),
        source: caller.source(),
        id: caller.id().to_string(),
        scope: SessionScope::Owned,
        acp_agent: None,
        agent_name: preferred_agent_name(None, meta, stored_names),
        title: caller.key(),
        cwd: meta.and_then(|m| m.cwd.clone()),
        git_branch: None,
        status,
        activity: SessionActivity::Working,
        state: live_state(status, pending_permission, pending_question),
        pending_permission,
        pending_question,
        needs_user,
        waiting_since: waiting_ms.map(iso_ms),
        created_by: meta.map(|m| m.created_by.clone()),
        report_to: meta.map(|m| m.report_to.clone()),
        can_receive: true,
        archived: false,
        updated_at: meta.map(|m| m.created_at.clone()).unwrap_or_default(),
    }
}

/// The `from-name` a session's messages carry: its own name, never Droppen's.
///
/// `Droppen` is the name Droppen's own status receipts go by
/// ([`super::status`]), so a session that calls itself that — by agent name or
/// title — is named by its ref instead.
fn sender_display_name(
    paths: &Paths,
    caller: &AgentsCaller,
    summary: Option<&SessionSummary>,
    meta: Option<&AgentSessionMeta>,
) -> String {
    let stored = droppen_sessions::agent_names::get(paths, caller.source(), caller.id());
    let name = chosen_display_name(caller, summary, meta, stored.as_ref());
    if super::status::is_reserved_name(&name) {
        caller.key()
    } else {
        name
    }
}

fn chosen_display_name(
    caller: &AgentsCaller,
    summary: Option<&SessionSummary>,
    meta: Option<&AgentSessionMeta>,
    stored: Option<&droppen_sessions::agent_names::StoredAgentNames>,
) -> String {
    if let Some(name) = preferred_agent_name(summary, meta, stored) {
        return name;
    }
    if let Some(summary) = summary {
        let prefix = summary
            .acp_agent
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| caller.source().as_str());
        let title = summary.title.trim();
        if !title.is_empty() {
            let short: String = title.chars().take(48).collect();
            return format!("{prefix}: {short}");
        }
        return prefix.to_string();
    }
    caller.key()
}

/// Target resolved across listed sessions or freshly spawned live residents.
pub(super) enum ResolvedTarget {
    Summary(Box<SessionSummary>),
    FreshResident {
        source: Source,
        id: String,
        meta: Option<AgentSessionMeta>,
    },
}

impl ResolvedTarget {
    fn source(&self) -> Source {
        match self {
            ResolvedTarget::Summary(s) => s.source,
            ResolvedTarget::FreshResident { source, .. } => *source,
        }
    }

    fn id(&self) -> &str {
        match self {
            ResolvedTarget::Summary(s) => &s.id,
            ResolvedTarget::FreshResident { id, .. } => id,
        }
    }

    pub(super) fn key(&self) -> String {
        key_of(self.source(), self.id())
    }

    fn cwd(&self) -> Option<&str> {
        match self {
            ResolvedTarget::Summary(s) => s.cwd.0.as_deref(),
            ResolvedTarget::FreshResident { meta, .. } => meta.as_ref().and_then(|m| m.cwd.as_deref()),
        }
    }

    fn file_path(&self) -> Option<&Path> {
        match self {
            ResolvedTarget::Summary(s) if !s.file_path.is_empty() => Some(Path::new(&s.file_path)),
            _ => None,
        }
    }
}

/// Unified target resolver supporting `<source>/<id>`, `agentName`, `@agentName`,
/// and freshly spawned live residents whose transcript has not hit disk yet.
pub(super) async fn resolve_target(
    drive: &crate::Drive,
    target: &str,
    sessions: &[&SessionSummary],
    all_meta: &HashMap<String, AgentSessionMeta>,
) -> Result<ResolvedTarget, ApiError> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err(ApiError::bad_request("target is required"));
    }
    if let Some(parsed) = AgentsCaller::parse(trimmed) {
        if let Some(found) = sessions
            .iter()
            .copied()
            .find(|s| s.source == parsed.source() && s.id == parsed.id())
        {
            return Ok(ResolvedTarget::Summary(Box::new(found.clone())));
        }
        let source = parsed.source();
        let id = parsed.id().to_string();
        if !drive.transcripts.is_archived(&drive.paths, source, &id).await
            && drive.providers.has_resident(source, &id)
        {
            // If a summary already exists on disk (e.g. an instant chat or an
            // external session deliberately excluded from `sessions`), never
            // fall through to `FreshResident`.
            if drive.transcripts.find_summary(&drive.paths, source, &id).await.is_some() {
                return Err(ApiError::not_found(format!("target session not found: {trimmed}")));
            }
            let meta = all_meta.get(&key_of(source, &id)).cloned();
            if meta
                .as_ref()
                .and_then(|m| m.cwd.as_deref())
                .is_some_and(|c| is_chat_path(&drive.paths, Path::new(c)))
            {
                return Err(ApiError::not_found(format!("target session not found: {trimmed}")));
            }
            return Ok(ResolvedTarget::FreshResident { source, id, meta });
        }
        return Err(ApiError::not_found(format!("target session not found: {trimmed}")));
    }

    let name = trimmed.strip_prefix('@').unwrap_or(trimmed);
    if name.is_empty() {
        return Err(ApiError::bad_request("target is required"));
    }

    observe_owned_names(drive, sessions, all_meta);
    let all_names = droppen_sessions::agent_names::all(&drive.paths);

    // Tier 1: each session's single stable canonical name (`agent_names.primary`,
    // falling back to legacy `agent-meta.agent_name` when no canonical row
    // exists yet). Canonical names ALWAYS take precedence over ephemeral live
    // `<dir>-<2hex>` derived names (`unique canonical hit > unique live hit > 409`)
    // so another session rolling a colliding derived name in the same directory
    // can never silently hijack messages addressed to an offline canonical owner.
    let stable_name_of = |k: &str| -> Option<&str> {
        all_names
            .get(k)
            .and_then(|stored| stored.primary())
            .or_else(|| all_meta.get(k).and_then(|m| m.agent_name.as_deref()).filter(|s| !s.is_empty()))
    };

    let mut matches: Vec<ResolvedTarget> = Vec::new();
    let mut seen_keys: HashSet<String> = HashSet::new();

    for summary in sessions {
        let k = key_of(summary.source, &summary.id);
        if stable_name_of(&k) == Some(name) && seen_keys.insert(k) {
            matches.push(ResolvedTarget::Summary(Box::new((*summary).clone())));
        }
    }

    // Fallback to `agent-meta` / persisted canonical name + live resident for
    // freshly spawned sessions whose transcript has not hit disk yet.
    for (k, meta) in all_meta {
        if stable_name_of(k) != Some(name) || seen_keys.contains(k) {
            continue;
        }
        let Some(parsed) = AgentsCaller::parse(k) else {
            continue;
        };
        if meta
            .cwd
            .as_deref()
            .is_some_and(|c| is_chat_path(&drive.paths, Path::new(c)))
        {
            continue;
        }
        if !drive.transcripts.is_archived(&drive.paths, parsed.source(), parsed.id()).await
            && drive.providers.has_resident(parsed.source(), parsed.id())
        {
            seen_keys.insert(k.clone());
            matches.push(ResolvedTarget::FreshResident {
                source: parsed.source(),
                id: parsed.id().to_string(),
                meta: Some(meta.clone()),
            });
        }
    }

    match matches.len() {
        1 => return Ok(matches.into_iter().next().expect("one canonical match")),
        n if n > 1 => {
            let mut refs: Vec<String> = matches.iter().map(ResolvedTarget::key).collect();
            refs.sort();
            return Err(ApiError::conflict(format!(
                "multiple sessions share agent name '{name}'; specify one of: {}",
                refs.join(", ")
            )));
        }
        _ => {}
    }

    // Tier 2: currently live derived peer name (`summary.agent_name`), ONLY
    // when no session (active OR archived) owns `name` as its canonical/meta
    // name. Allows reaching a running cold-resumed session by its current live
    // name without letting it shadow any active or archived canonical owner.
    let mut live_matches: Vec<ResolvedTarget> = Vec::new();
    let mut live_seen: HashSet<String> = HashSet::new();
    for summary in sessions {
        if summary.agent_name.as_deref() == Some(name) {
            let k = key_of(summary.source, &summary.id);
            let claimed_by_other = all_names
                .iter()
                .any(|(other_k, stored)| other_k != &k && stored.primary() == Some(name))
                || all_meta.iter().any(|(other_k, meta)| {
                    other_k != &k
                        && !all_names.contains_key(other_k)
                        && meta.agent_name.as_deref() == Some(name)
                });
            if claimed_by_other {
                continue;
            }
            if live_seen.insert(k) {
                live_matches.push(ResolvedTarget::Summary(Box::new((*summary).clone())));
            }
        }
    }
    match live_matches.len() {
        1 => Ok(live_matches.into_iter().next().expect("one live match")),
        0 => Err(ApiError::not_found(format!("target agent not found: {trimmed}"))),
        _ => {
            let mut refs: Vec<String> = live_matches.iter().map(ResolvedTarget::key).collect();
            refs.sort();
            Err(ApiError::conflict(format!(
                "multiple live sessions share agent name '{name}'; specify one of: {}",
                refs.join(", ")
            )))
        }
    }
}

/// Verify that the authenticated caller belongs to an active, owned, non-chat
/// session on this Droppen instance.
pub(super) async fn validate_caller(
    drive: &crate::Drive,
    caller: &AgentsCaller,
    listed: Option<&[SessionSummary]>,
) -> Result<Option<SessionSummary>, ApiError> {
    let forbidden = || ApiError::new(StatusCode::FORBIDDEN, "caller session is not allowed on the agent bus");
    if let Some(sessions) = listed {
        if let Some(summary) = sessions.iter().find(|s| {
            s.source == caller.source()
                && s.id == caller.id()
                && s.scope == SessionScope::Owned
                && !is_chat(&drive.paths, s)
        }) {
            return Ok(Some(summary.clone()));
        }
    }
    if let Some(summary) = drive.transcripts.find_summary(&drive.paths, caller.source(), caller.id()).await {
        if summary.scope == SessionScope::Owned && !is_chat(&drive.paths, &summary) {
            return Ok(Some(summary));
        }
        return Err(forbidden());
    }
    if !drive.transcripts.is_archived(&drive.paths, caller.source(), caller.id()).await
        && drive.providers.has_resident(caller.source(), caller.id())
    {
        return Ok(None);
    }
    Err(forbidden())
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn parse_rfc3339_filter(raw: Option<&str>) -> Result<Option<chrono::DateTime<chrono::FixedOffset>>, ApiError> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    chrono::DateTime::parse_from_rfc3339(raw)
        .map(Some)
        .map_err(|_| ApiError::bad_request("invalid updatedSince: expected ISO-8601 / RFC 3339 timestamp"))
}

fn validate_reason(raw: &str) -> Result<String, ApiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ApiError::bad_request("reason is required"));
    }
    if trimmed.chars().count() > MAX_REASON_CHARS {
        return Err(ApiError::bad_request(format!(
            "reason exceeds the {MAX_REASON_CHARS} character limit"
        )));
    }
    Ok(trimmed.to_string())
}

fn validate_idempotency_key(raw: &str) -> Result<String, ApiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_IDEMPOTENCY_KEY_CHARS {
        return Err(ApiError::bad_request(format!(
            "idempotencyKey must be 1..={MAX_IDEMPOTENCY_KEY_CHARS} characters"
        )));
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_ascii_control()) {
        return Err(ApiError::bad_request(
            "idempotencyKey must not contain whitespace or control characters",
        ));
    }
    Ok(trimmed.to_string())
}

/// What `start_session`'s `account` asked for, checked against the stored accounts.
#[derive(Debug, Clone, PartialEq, Eq)]
enum AccountPick {
    /// Absent: wherever New Session starts a session that names no account.
    Unset,
    /// `null` or `"local"`: the CLI's own login.
    Local,
    /// A stored account of the session's CLI.
    Account { id: String, name: String },
}

/// `start_session`'s `account`, read the way `POST /api/sessions/new` reads
/// `accountId` — absent, `null` for the local login, or an account — and
/// refused up front for what that route's spawn would refuse: an account
/// nothing names, or one that logs in the other CLI. Refused before a start
/// slot is taken, so a typo costs the caller nothing.
///
/// A name stands for the id while exactly one account of the session's CLI
/// carries it; `local` always means the CLI's own login.
async fn account_pick(drive: &crate::Drive, source: Source, raw: Option<Option<&str>>) -> Result<AccountPick, ApiError> {
    let wanted = match raw {
        None => return Ok(AccountPick::Unset),
        Some(None) => return Ok(AccountPick::Local),
        Some(Some(raw)) => raw.trim(),
    };
    // An empty pick is a malformed one, as the UI's `accountId` schema has it:
    // the default is asked for by leaving `account` out.
    if wanted.is_empty() {
        return Err(ApiError::bad_request(
            "account is empty: leave it out for the default account, or pass \"local\" or null for the CLI's own login",
        ));
    }
    let provider = AccountProvider::of(source);
    let local = wanted.eq_ignore_ascii_case(LOCAL_ACCOUNT);
    let Some(provider) = provider else {
        return if local {
            Ok(AccountPick::Local)
        } else {
            Err(ApiError::bad_request(
                "an ACP agent runs on its own configuration: account is only for claude and codex sessions",
            ))
        };
    };
    let stored = drive.accounts.list().await;
    if local {
        // "local" is the CLI's own login; an account somebody labelled so is
        // reachable by its id, never by a name that already means something else.
        let labelled: Vec<&str> = stored
            .iter()
            .filter(|account| account.provider == provider && account.label.trim().eq_ignore_ascii_case(LOCAL_ACCOUNT))
            .map(|account| account.id.as_str())
            .collect();
        if !labelled.is_empty() {
            return Err(ApiError::bad_request(format!(
                "\"local\" is ambiguous: it is the CLI's own login and also the name of {} account {}; pick that account by its id, or pass null for the CLI's own login",
                provider.label(),
                labelled.join(", ")
            )));
        }
        return Ok(AccountPick::Local);
    }
    let shown = truncate_chars(wanted, MAX_TITLE_CHARS);
    let by_id = droppen_accounts::store::is_uuid(wanted);
    let (own, other): (Vec<_>, Vec<_>) = stored
        .into_iter()
        .filter(|account| {
            if by_id {
                account.id.eq_ignore_ascii_case(wanted)
            } else {
                account.label.trim().eq_ignore_ascii_case(wanted)
            }
        })
        .partition(|account| account.provider == provider);
    match own.as_slice() {
        [account] => Ok(AccountPick::Account {
            id: account.id.clone(),
            name: account.label.clone(),
        }),
        [] if !other.is_empty() => Err(droppen_accounts::provider_mismatch()),
        [] => Err(ApiError::bad_request(format!(
            "unknown account: {shown}; list_accounts names the accounts start_session can use"
        ))),
        several => Err(ApiError::bad_request(format!(
            "more than one {} account is named {shown}; pass its id instead: {}",
            provider.label(),
            several.iter().map(|account| account.id.as_str()).collect::<Vec<_>>().join(", ")
        ))),
    }
}

// ------------------------------------------------------------------ handlers

/// `GET /api/agents` — list non-chat sessions visible on the local bus with pagination and pending state.
pub async fn list_agents(
    State(state): State<DriveState>,
    caller: AgentsCaller,
    ApiQuery(query): ApiQuery<ListAgentsQuery>,
) -> Result<Json<ListAgentsResponse>, ApiError> {
    let drive = &state.drive;
    let updated_since = parse_rfc3339_filter(query.updated_since.as_deref())?;
    let limit = query.limit.unwrap_or(DEFAULT_LIST_LIMIT).clamp(1, MAX_LIST_LIMIT);
    let offset = query.offset.unwrap_or(0);
    let active_only = query.active_only.unwrap_or(false);
    let scope_filter = if query.include_external.unwrap_or(false) {
        ScopeFilter::All
    } else {
        ScopeFilter::Owned
    };

    let bindings = drive.accounts.session_account_map().await;
    let drivers = drive.providers.driver_states();
    let sessions = drive
        .transcripts
        .list_and_filter(&drive.paths, &bindings, &drivers, None, None, scope_filter)
        .await;

    let caller_summary = validate_caller(drive, &caller, Some(&sessions)).await?;

    let pending_perms = drive.injections.host.permissions().all_pending();
    let pending_questions = drive.injections.host.questions().all_pending();
    let pending = PendingIndex::from_stores(&pending_perms, &pending_questions);
    let all_meta = store::all_meta(&drive.paths);
    let session_refs: Vec<&SessionSummary> = sessions.iter().collect();
    observe_owned_names(drive, &session_refs, &all_meta);
    let all_names = droppen_sessions::agent_names::all(&drive.paths);

    let caller_ref = caller.key();
    let caller_peer = caller_summary
        .as_ref()
        .map(|s| to_peer(drive, s, &pending, all_meta.get(&caller_ref), all_names.get(&caller_ref)).0)
        .unwrap_or_else(|| fallback_self_peer(drive, &caller, &pending, all_meta.get(&caller_ref), all_names.get(&caller_ref)));

    let created_by_filter = query
        .created_by
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|v| if v == "self" { caller_ref.as_str() } else { v });

    let mut rows: Vec<(AgentPeer, Option<i64>)> = sessions
        .iter()
        .filter(|s| !(s.source == caller.source() && s.id == caller.id()))
        .filter(|s| !is_chat(&drive.paths, s))
        .filter(|s| query.source.is_none_or(|wanted| s.source == wanted))
        .filter(|s| {
            query
                .cwd
                .as_deref()
                .filter(|c| !c.is_empty())
                .is_none_or(|prefix| {
                    s.cwd
                        .0
                        .as_deref()
                        .is_some_and(|cwd| Path::new(cwd).starts_with(Path::new(prefix)))
                })
        })
        .filter(|s| !active_only || s.status != SessionStatus::Idle)
        .filter(|s| query.activity.is_none_or(|wanted| s.activity == wanted))
        .filter(|s| {
            updated_since.is_none_or(|since| {
                chrono::DateTime::parse_from_rfc3339(&s.updated_at)
                    .map(|ts| ts >= since)
                    .unwrap_or_else(|_| s.updated_at.as_str() >= since.to_rfc3339().as_str())
            })
        })
        .map(|s| {
            let k = key_of(s.source, &s.id);
            to_peer(drive, s, &pending, all_meta.get(&k), all_names.get(&k))
        })
        .filter(|(peer, _)| query.needs_user.is_none_or(|wanted| peer.needs_user == wanted))
        .filter(|(peer, _)| created_by_filter.is_none_or(|wanted| peer.created_by.as_deref() == Some(wanted)))
        .collect();

    if query.include_archived.unwrap_or(false) && !active_only {
        let active_keys: HashSet<(Source, String)> = sessions.iter().map(|s| (s.source, s.id.clone())).collect();
        let archived = drive
            .transcripts
            .list_archived(&drive.paths, &bindings, query.source, scope_filter)
            .await;
        for s in archived {
            if s.source == caller.source() && s.id == caller.id() {
                continue;
            }
            if active_keys.contains(&(s.source, s.id.clone())) || is_chat(&drive.paths, &s) {
                continue;
            }
            if query
                .cwd
                .as_deref()
                .filter(|c| !c.is_empty())
                .is_some_and(|prefix| {
                    !s.cwd
                        .0
                        .as_deref()
                        .is_some_and(|cwd| Path::new(cwd).starts_with(Path::new(prefix)))
                })
            {
                continue;
            }
            if query.activity.is_some_and(|wanted| wanted != SessionActivity::Idle) {
                continue;
            }
            if updated_since.is_some_and(|since| {
                !chrono::DateTime::parse_from_rfc3339(&s.updated_at)
                    .map(|ts| ts >= since)
                    .unwrap_or_else(|_| s.updated_at.as_str() >= since.to_rfc3339().as_str())
            }) {
                continue;
            }
            let k = key_of(s.source, &s.id);
            let (peer, wait) = to_archived_peer(&s, all_meta.get(&k), all_names.get(&k));
            if query.needs_user.is_some_and(|wanted| peer.needs_user != wanted) {
                continue;
            }
            if created_by_filter.is_some_and(|wanted| peer.created_by.as_deref() != Some(wanted)) {
                continue;
            }
            rows.push((peer, wait));
        }
    }

    // Sort priority:
    // 0: needs_user (oldest waiting_since first)
    // 1: active (status != Idle or activity != Idle), newest updated_at first
    // 2: idle, newest updated_at first
    // 3: archived, newest updated_at first
    rows.sort_by(|(a, a_wait), (b, b_wait)| {
        let rank = |p: &AgentPeer| -> u8 {
            if p.archived {
                3
            } else if p.needs_user {
                0
            } else if p.status != SessionStatus::Idle || p.activity != SessionActivity::Idle {
                1
            } else {
                2
            }
        };
        let ra = rank(a);
        let rb = rank(b);
        ra.cmp(&rb)
            .then_with(|| {
                if ra == 0 {
                    a_wait.cmp(b_wait)
                } else {
                    std::cmp::Ordering::Equal
                }
            })
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| a.peer_ref.cmp(&b.peer_ref))
    });

    let total = rows.len();
    let agents: Vec<AgentPeer> = rows.into_iter().skip(offset).take(limit).map(|(p, _)| p).collect();
    let has_more = offset.saturating_add(agents.len()) < total;

    Ok(Json(ListAgentsResponse {
        caller: caller_peer,
        agents,
        total,
        offset,
        limit,
        has_more,
    }))
}

/// `POST /api/agents/send` — deliver a cross-session message to another owned session.
pub async fn send_agent_message(
    State(state): State<DriveState>,
    caller: AgentsCaller,
    ApiJson(body): ApiJson<SendAgentMessageBody>,
) -> Result<Json<SendAgentMessageResponse>, ApiError> {
    let drive = &state.drive;
    let bindings = drive.accounts.session_account_map().await;
    let drivers = drive.providers.driver_states();
    let sessions = drive
        .transcripts
        .list_and_filter(&drive.paths, &bindings, &drivers, None, None, ScopeFilter::Owned)
        .await;

    let caller_summary = validate_caller(drive, &caller, Some(&sessions)).await?;

    let message = body.message.trim();
    if message.is_empty() {
        return Err(ApiError::bad_request("message is empty"));
    }
    if message.len() > MAX_MESSAGE_BYTES {
        return Err(ApiError::bad_request(format!(
            "message exceeds the {} KiB limit",
            MAX_MESSAGE_BYTES / 1024
        )));
    }

    let reason = body
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(ref r) = reason {
        if r.chars().count() > MAX_REASON_CHARS {
            return Err(ApiError::bad_request(format!(
                "reason exceeds the {MAX_REASON_CHARS} character limit"
            )));
        }
    }

    let eligible_targets: Vec<&SessionSummary> = sessions.iter().filter(|s| !is_chat(&drive.paths, s)).collect();
    let all_meta = store::all_meta(&drive.paths);
    let resolved = resolve_target(drive, &body.target, &eligible_targets, &all_meta).await?;
    let target_source = resolved.source();
    let target_id = resolved.id().to_string();
    let target_ref = resolved.key();
    let caller_ref = caller.key();

    if target_source == caller.source() && target_id == caller.id() {
        return Err(ApiError::bad_request("cannot send a message to yourself"));
    }

    if let ResolvedTarget::Summary(ref target) = resolved {
        if !can_receive(drive, target) {
            return Err(ApiError::conflict(
                drive
                    .providers
                    .send_block(target)
                    .unwrap_or_else(|| "target session cannot receive cross-session messages".to_string()),
            ));
        }
        let (can_send, reason) = drive.transcripts.sendability(
            target.source,
            target.scope,
            target.status,
            drive.providers.is_running(target.source, &target.id),
            drive.providers.has_resident(target.source, &target.id),
        );
        if !can_send {
            return Err(ApiError::conflict(
                reason.unwrap_or_else(|| "target session cannot accept input right now".to_string()),
            ));
        }
    }

    let reservation = drive
        .agents
        .reserve(&caller_ref, &target_ref, Instant::now())
        .map_err(|err| match err {
            ThrottleError::RateLimited => ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "cross-session rate limit reached for this target; wait before sending again",
            ),
            // Other calls' quotas: `reserve` refuses only on the pair's rate.
            // Named rather than `_`, so a new refusal has to be placed here.
            ThrottleError::StartRateLimited | ThrottleError::ActiveSpawnLimitExceeded | ThrottleError::AnswerRateLimited => {
                ApiError::new(StatusCode::TOO_MANY_REQUESTS, "agent bus rate limit reached")
            }
        })?;
    let hop = reservation.hop();

    let from_name = sender_display_name(&drive.paths, &caller, caller_summary.as_ref(), all_meta.get(&caller_ref));
    let wrapped = wrap_cross_session_message(&caller_ref, &from_name, hop, message);
    let qid = uuid::Uuid::new_v4().to_string();
    let queue_end = body
        .queue_position
        .unwrap_or_else(|| body.delivery.default_queue_position());
    let interrupt = body.delivery == SendDeliveryMode::Interrupt;
    // The target's driver stops its turn in flight as it queues the message
    // (`SendOptions::interrupt`). A session no driver here holds has no queue
    // to jump; a run it inherited from an earlier server is stopped first.
    let mut interrupted =
        interrupt && !drive.providers.has_resident(target_source, &target_id) && drive.providers.interrupt(target_source, &target_id);

    // The target's own account, model and permission mode, untouched; see
    // `bus_send_options`.
    let mut options = bus_send_options(drive, target_source, &target_id, resolved.file_path()).await;
    options.message_id = Some(qid.clone());
    options.queue_at = queue_end.into();
    options.interrupt = interrupt;
    // On record before it is handed over, so a turn that takes it at once
    // finds it: the message carries the depth of the caller's turn into the
    // target's.
    let input = super::status::note_bus_input(drive, target_source, &target_id, Some(&qid), &caller_ref);
    let sent = match drive
        .providers
        .send_to_session(target_source, &target_id, resolved.cwd(), &wrapped, &options)
        .await
    {
        Ok(sent) => {
            reservation.commit();
            interrupted |= sent.interrupted;
            sent
        }
        Err(error) => {
            reservation.rollback();
            drive.agent_status.forget_token(target_source, &target_id, input);
            return Err(ApiError::conflict(
                error.client_message("failed to deliver cross-session message"),
            ));
        }
    };

    let (delivery_status, steer_note) = if !sent.queued {
        (SendDeliveryStatus::Delivered, None)
    } else if body.delivery == SendDeliveryMode::Steer {
        match drive.providers.steer_queued_message(target_source, &target_id, &qid).await {
            QueueOutcome::Done | QueueOutcome::AlreadySteered => (SendDeliveryStatus::Steered, None),
            QueueOutcome::Unknown => (SendDeliveryStatus::Delivered, None),
            QueueOutcome::Refused { reason } => (
                SendDeliveryStatus::Queued,
                Some(format!(
                    "{reason}; message remains queued (use delivery='interrupt' to cancel the active turn first)"
                )),
            ),
            QueueOutcome::NeedsRestart { .. } => (
                SendDeliveryStatus::Queued,
                Some("session requires a restart before steering; message remains queued".to_string()),
            ),
            QueueOutcome::NoResident | QueueOutcome::Unreachable => (
                SendDeliveryStatus::Queued,
                Some("target session resident is unavailable for steering; message remains queued".to_string()),
            ),
        }
    } else {
        (SendDeliveryStatus::Queued, None)
    };
    let queued = delivery_status == SendDeliveryStatus::Queued;
    // Where the driver put it, as it put it there; the queue as it stands now
    // for a provider that does not say.
    let queue_position = if queued {
        sent.position.or_else(|| {
            drive.providers.resident_info(target_source, &target_id).and_then(|info| {
                info.queued_messages
                    .iter()
                    .position(|msg| msg.id == qid)
                    .map(|idx| idx + 1)
            })
        })
    } else {
        None
    };

    store::record_audit(
        &drive.paths,
        &caller_ref,
        "send_message",
        Some(&target_ref),
        Some(&qid),
        &format!(
            "sent cross-session message (delivery={}, queue={}, status={}, hop={hop}, interrupted={interrupted})",
            body.delivery.as_str(),
            queue_end.as_str(),
            delivery_status.as_str(),
        ),
        reason.as_deref(),
        message,
    );
    state.global.request_refresh(Some((target_source, &target_id)));
    tracing::info!(
        from = %caller_ref,
        to = %target_ref,
        hop,
        delivery = body.delivery.as_str(),
        queue = queue_end.as_str(),
        delivery_status = delivery_status.as_str(),
        queue_position,
        interrupted,
        qid = %qid,
        "agents: delivered cross-session message"
    );

    Ok(Json(SendAgentMessageResponse {
        accepted: true,
        queued,
        delivery_status,
        qid,
        queue_position,
        queue_end: queued.then_some(queue_end),
        interrupted,
        steer_note,
        target: target_ref,
        hop,
    }))
}

/// `POST /api/agents/queue/cancel` — cancel an unsteered queued message on another owned session.
pub async fn cancel_agent_queued_message(
    State(state): State<DriveState>,
    caller: AgentsCaller,
    ApiJson(body): ApiJson<CancelQueuedMessageBody>,
) -> Result<Json<CancelQueuedMessageResponse>, ApiError> {
    let drive = &state.drive;
    let bindings = drive.accounts.session_account_map().await;
    let drivers = drive.providers.driver_states();
    let sessions = drive
        .transcripts
        .list_and_filter(&drive.paths, &bindings, &drivers, None, None, ScopeFilter::Owned)
        .await;

    validate_caller(drive, &caller, Some(&sessions)).await?;

    let qid = body.qid.trim();
    if qid.is_empty() {
        return Err(ApiError::bad_request("qid is required"));
    }

    let reason = body
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(ref r) = reason {
        if r.chars().count() > MAX_REASON_CHARS {
            return Err(ApiError::bad_request(format!(
                "reason exceeds the {MAX_REASON_CHARS} character limit"
            )));
        }
    }

    let eligible_targets: Vec<&SessionSummary> = sessions.iter().filter(|s| !is_chat(&drive.paths, s)).collect();
    let all_meta = store::all_meta(&drive.paths);
    let resolved = resolve_target(drive, &body.target, &eligible_targets, &all_meta).await?;
    let target_source = resolved.source();
    let target_id = resolved.id().to_string();
    let target_ref = resolved.key();
    let caller_ref = caller.key();

    if target_source == caller.source() && target_id == caller.id() {
        return Err(ApiError::bad_request(
            "cannot cancel queued messages on your own session",
        ));
    }

    match drive
        .providers
        .drop_queued_message(target_source, &target_id, qid)
        .await
    {
        QueueOutcome::Done => drive.agent_status.forget_input(&target_ref, qid),
        QueueOutcome::NoResident => {
            return Err(ApiError::not_found("this server holds no queue for that session"));
        }
        QueueOutcome::Unknown => {
            return Err(ApiError::not_found(
                "no such queued message; it may already have started",
            ));
        }
        QueueOutcome::AlreadySteered => {
            return Err(ApiError::conflict(
                "that message was already steered into the running session and cannot be cancelled",
            ));
        }
        QueueOutcome::Refused { reason } => return Err(ApiError::conflict(reason)),
        QueueOutcome::NeedsRestart { .. } => {
            return Err(ApiError::conflict(
                "target session requires a restart before modifying its queue",
            ));
        }
        QueueOutcome::Unreachable => {
            return Err(ApiError::conflict(
                "target session is temporarily unreachable; retry shortly",
            ));
        }
    }

    store::record_audit(
        &drive.paths,
        &caller_ref,
        "cancel_queued_message",
        Some(&target_ref),
        Some(qid),
        "cancelled queued cross-session message",
        reason.as_deref(),
        qid,
    );
    state.global.request_refresh(Some((target_source, &target_id)));
    tracing::info!(
        caller = %caller_ref,
        target = %target_ref,
        qid = %qid,
        "agents: cancelled queued message"
    );

    Ok(Json(CancelQueuedMessageResponse {
        cancelled: true,
        target: target_ref,
        qid: qid.to_string(),
    }))
}

/// `GET /api/agents/{source}/{id}/transcript` — legacy path-addressed read endpoint.
pub async fn read_agent_transcript(
    State(state): State<DriveState>,
    caller: AgentsCaller,
    ApiPath((source, id)): ApiPath<(Source, String)>,
    ApiQuery(query): ApiQuery<ReadAgentTranscriptQuery>,
) -> Result<Json<ReadAgentTranscriptResponse>, ApiError> {
    read_transcript_common(state, caller, key_of(source, &id), query.limit, query.include_tools).await
}

/// `GET /api/agents/transcript?target=...` — unified target-addressed read endpoint.
pub async fn read_agent_transcript_by_target(
    State(state): State<DriveState>,
    caller: AgentsCaller,
    ApiQuery(query): ApiQuery<ReadAgentTranscriptByTargetQuery>,
) -> Result<Json<ReadAgentTranscriptResponse>, ApiError> {
    read_transcript_common(state, caller, query.target, query.limit, query.include_tools).await
}

async fn read_transcript_common(
    state: DriveState,
    caller: AgentsCaller,
    target: String,
    limit: Option<usize>,
    include_tools: Option<bool>,
) -> Result<Json<ReadAgentTranscriptResponse>, ApiError> {
    let drive = &state.drive;
    let bindings = drive.accounts.session_account_map().await;
    let drivers = drive.providers.driver_states();
    // Read-only access admits non-chat external sessions as well as owned sessions.
    let sessions = drive
        .transcripts
        .list_and_filter(&drive.paths, &bindings, &drivers, None, None, ScopeFilter::All)
        .await;

    validate_caller(drive, &caller, Some(&sessions)).await?;

    let limit = limit.unwrap_or(DEFAULT_TRANSCRIPT_LIMIT).clamp(1, MAX_TRANSCRIPT_LIMIT);
    let include_tools = include_tools.unwrap_or(false);

    let eligible: Vec<&SessionSummary> = sessions.iter().filter(|s| !is_chat(&drive.paths, s)).collect();
    let all_meta = store::all_meta(&drive.paths);
    let resolved = resolve_target(drive, &target, &eligible, &all_meta).await?;
    let source = resolved.source();
    let id = resolved.id().to_string();
    let target_ref = key_of(source, &id);
    let meta = all_meta.get(&target_ref);

    let not_found = || ApiError::not_found("session not found");

    let state_now = feed::load_session_state(drive, source, &id).await;
    let Some(state_now) = state_now else {
        // Freshly spawned session whose first transcript line has not landed yet.
        if let ResolvedTarget::FreshResident { meta: fresh_meta, .. } = resolved {
            let meta = fresh_meta.as_ref().or(meta);
            let resident = drive.providers.resident_info(source, &id);
            let activity = resident
                .as_ref()
                .map(droppen_sessions::ResidentInfo::activity)
                .unwrap_or(SessionActivity::Working);
            let status = if matches!(activity, SessionActivity::Working | SessionActivity::Queued) {
                SessionStatus::Running
            } else {
                SessionStatus::Idle
            };
            let caps = drive.providers.capabilities(source);
            let pending_permission_count = if caps.permissions {
                drive.injections.host.permissions().pending_for(&id).len()
            } else {
                0
            };
            let pending_question_count = if caps.questions {
                drive.injections.host.questions().pending_for(&id).len()
            } else {
                0
            };
            let queued_messages = queued_messages_from(resident.as_ref());
            let title = drive
                .titles
                .read()
                .await
                .get(&droppen_sessions::reference::title_key(source, &id))
                .cloned()
                .unwrap_or_else(|| target_ref.clone());
            let stored_names = droppen_sessions::agent_names::get(&drive.paths, source, &id);
            return Ok(Json(ReadAgentTranscriptResponse {
                target: target_ref,
                source,
                id,
                scope: SessionScope::Owned,
                agent_name: preferred_agent_name(None, meta, stored_names.as_ref()),
                title,
                cwd: meta.and_then(|m| m.cwd.clone()),
                git_branch: None,
                status,
                activity,
                created_by: meta.map(|m| m.created_by.clone()),
                report_to: meta.map(|m| m.report_to.clone()),
                pending_permission: pending_permission_count > 0,
                pending_question: pending_question_count > 0,
                pending_permission_count,
                pending_question_count,
                queued_messages,
                items: Vec::new(),
            }));
        }
        return Err(not_found());
    };

    if is_chat(&drive.paths, &state_now.summary) {
        return Err(not_found());
    }

    let kept_rev = match file_signature(Path::new(&state_now.summary.file_path)).await {
        Some(sig) => {
            let transcript = drive
                .transcripts
                .load(&drive.paths, source, Path::new(&state_now.summary.file_path), &sig)
                .await;
            let mut filtered: Vec<AgentTranscriptItem> = transcript
                .items
                .iter()
                .filter(|item| match item.kind {
                    ItemKind::Text | ItemKind::Compact | ItemKind::Command => true,
                    ItemKind::ToolUse => include_tools,
                    ItemKind::Thinking | ItemKind::ToolResult => false,
                })
                .map(|item| AgentTranscriptItem {
                    role: item.role,
                    kind: item.kind,
                    text: truncate_chars(&item.text, MAX_ITEM_CHARS),
                    tool_name: (item.kind == ItemKind::ToolUse).then(|| item.tool_name.0.clone()).flatten(),
                    is_error: item.is_error,
                    timestamp: item.timestamp.0.clone(),
                })
                .collect();

            if filtered.len() > limit {
                filtered = filtered.split_off(filtered.len() - limit);
            }

            let mut kept_rev = Vec::with_capacity(filtered.len());
            let mut used = 0usize;
            for item in filtered.into_iter().rev() {
                let len = item.text.len() + 64;
                if !kept_rev.is_empty() && used + len > MAX_TRANSCRIPT_BYTES {
                    break;
                }
                used += len;
                kept_rev.push(item);
            }
            kept_rev.reverse();
            kept_rev
        }
        None if drive.providers.has_resident(source, &id) => Vec::new(),
        None => return Err(not_found()),
    };

    let pending_permission_count = state_now
        .permissions
        .iter()
        .filter(|p| p.state == PermissionState::Pending)
        .count();
    let pending_question_count = state_now
        .questions
        .iter()
        .filter(|q| q.state == QuestionState::Pending)
        .count();
    let resident = drive.providers.resident_info(source, &id);
    let queued_messages = queued_messages_from(resident.as_ref());

    let stored_names = droppen_sessions::agent_names::get(&drive.paths, source, &id);
    Ok(Json(ReadAgentTranscriptResponse {
        target: target_ref,
        source,
        id,
        scope: state_now.summary.scope,
        agent_name: preferred_agent_name(Some(&state_now.summary), meta, stored_names.as_ref()),
        title: state_now.summary.title,
        cwd: state_now.summary.cwd.0.or_else(|| meta.and_then(|m| m.cwd.clone())),
        git_branch: state_now.summary.git_branch.0,
        status: state_now.summary.status,
        activity: state_now.summary.activity,
        created_by: meta.map(|m| m.created_by.clone()),
        report_to: meta.map(|m| m.report_to.clone()),
        pending_permission: pending_permission_count > 0,
        pending_question: pending_question_count > 0,
        pending_permission_count,
        pending_question_count,
        queued_messages,
        items: kept_rev,
    }))
}

fn queued_messages_from(resident: Option<&droppen_sessions::ResidentInfo>) -> Vec<AgentQueuedMessage> {
    let Some(info) = resident else {
        return Vec::new();
    };
    info.queued_messages
        .iter()
        .enumerate()
        .map(|(idx, msg)| AgentQueuedMessage {
            qid: msg.id.clone(),
            position: idx + 1,
            text: truncate_chars(&msg.text, MAX_ITEM_CHARS),
            steered: msg.steered,
        })
        .collect()
}

/// `POST /api/agents/sessions` — spawn a new owned session without escalating permissions.
pub async fn start_agent_session(
    State(state): State<DriveState>,
    caller: AgentsCaller,
    ApiJson(body): ApiJson<StartAgentSessionBody>,
) -> Result<Json<StartAgentSessionResponse>, ApiError> {
    let drive = &state.drive;
    let bindings = drive.accounts.session_account_map().await;
    let drivers = drive.providers.driver_states();
    let owned_sessions = drive
        .transcripts
        .list_and_filter(&drive.paths, &bindings, &drivers, None, None, ScopeFilter::Owned)
        .await;

    let caller_summary = validate_caller(drive, &caller, Some(&owned_sessions)).await?;

    let initial_prompt = body.initial_prompt.trim();
    if initial_prompt.is_empty() {
        return Err(ApiError::bad_request("initialPrompt is empty"));
    }
    if initial_prompt.len() > MAX_MESSAGE_BYTES {
        return Err(ApiError::bad_request(format!(
            "initialPrompt exceeds the {} KiB limit",
            MAX_MESSAGE_BYTES / 1024
        )));
    }

    let title = body
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_owned);
    if let Some(ref title) = title {
        if title.chars().count() > MAX_TITLE_CHARS {
            return Err(ApiError::bad_request(format!(
                "title exceeds the {MAX_TITLE_CHARS} character limit"
            )));
        }
    }

    let source = body
        .source
        .unwrap_or_else(|| Source::parse("claude").expect("default claude source"));
    let model = body.model.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let effort = body.effort.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let permission = body
        .permission
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    drive.providers.check_start(source, body.acp_agent.as_deref())?;
    validate_flags(
        drive.providers.model_rule(source),
        model.as_deref(),
        effort.as_deref(),
        permission.as_deref(),
    )
    .map_err(ApiError::bad_request)?;
    let account = account_pick(drive, source, body.account.as_ref().map(Option::as_deref)).await?;

    let cwd_raw = body.cwd.trim();
    if cwd_raw.is_empty() {
        return Err(ApiError::bad_request("cwd is required"));
    }
    let resolved_cwd =
        droppen_files::resolve_safe(&drive.paths, Some(cwd_raw)).map_err(|e| e.into_api("invalid working directory"))?;
    if !tokio::fs::metadata(&resolved_cwd)
        .await
        .map(|m| m.is_dir())
        .unwrap_or(false)
    {
        return Err(ApiError::bad_request(format!(
            "not a directory: {}",
            resolved_cwd.display()
        )));
    }
    if is_chat_path(&drive.paths, &resolved_cwd) {
        return Err(ApiError::bad_request(
            "cannot start an agent session in the instant chats directory",
        ));
    }

    let caller_ref = caller.key();
    let report_to = body
        .report_to
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(caller_ref.as_str())
        .to_string();
    if report_to.chars().count() > MAX_TITLE_CHARS {
        return Err(ApiError::bad_request(format!(
            "reportTo exceeds the {MAX_TITLE_CHARS} character limit"
        )));
    }

    let idempotency_key = match body.idempotency_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(validate_idempotency_key(raw)?),
        None => None,
    };

    let ctx = StartSessionCtx {
        state: state.clone(),
        caller,
        caller_summary,
        owned_sessions,
        source,
        resolved_cwd: resolved_cwd.to_string_lossy().into_owned(),
        initial_prompt: initial_prompt.to_string(),
        acp_agent: body.acp_agent,
        title,
        model,
        effort,
        permission,
        account,
        report_to,
        status_receipts: body.status_receipts.unwrap_or(true),
    };

    let Some(key_raw) = idempotency_key else {
        return execute_start_session(ctx, None).await.map(Json);
    };

    let fallback_cwd = ctx.resolved_cwd.clone();
    let fallback_report_to = ctx.report_to.clone();
    let fallback_title = ctx.title.clone();
    let fallback_model = ctx.model.clone();
    let fallback_effort = ctx.effort.clone();
    let fallback_permission = ctx.permission.clone();
    let namespaced = format!("agent-start:{caller_ref}:{key_raw}");
    let receipts = drive.injections.host.receipts().clone();
    let claim_key = Key {
        id: &namespaced,
        kind: Kind::NewSession,
        source,
        session: None,
    };
    let answer = match idempotent::begin(&receipts, claim_key, |_| false).await? {
        Begun::Replay(answer) => idempotent::duplicate(answer),
        Begun::Owned { qid } => {
            let work = async move {
                let started = execute_start_session(ctx, Some(qid)).await?;
                let id = started.id.clone();
                Ok((to_answer(&started)?, Some(id)))
            };
            idempotent::settle(receipts, namespaced, work).await?
        }
    };
    if let Ok(parsed) = serde_json::from_value::<StartAgentSessionResponse>(answer.clone()) {
        return Ok(Json(parsed));
    }
    // Crash recovery: if a mid-flight process died after the provider launched
    // the session, `idempotent::stranded_answer` replays a minimal
    // `NewSessionResult { id, duplicate }` shape. Reconstruct the full response
    // rather than failing with 500.
    if let Ok(recovered) = serde_json::from_value::<crate::routes::NewSessionResult>(answer.clone()) {
        let meta = store::get_meta(&drive.paths, source, &recovered.id);
        let summary = drive.transcripts.find_summary(&drive.paths, source, &recovered.id).await;
        let session_ref = key_of(source, &recovered.id);
        let title = summary
            .as_ref()
            .map(|s| s.title.clone())
            .filter(|t| !t.trim().is_empty())
            .or(fallback_title);
        let stored_names = droppen_sessions::agent_names::get(&drive.paths, source, &recovered.id);
        return Ok(Json(StartAgentSessionResponse {
            session_ref,
            source,
            id: recovered.id,
            agent_name: preferred_agent_name(summary.as_ref(), meta.as_ref(), stored_names.as_ref()),
            title,
            cwd: summary
                .as_ref()
                .and_then(|s| s.cwd.0.clone())
                .or_else(|| meta.as_ref().and_then(|m| m.cwd.clone()))
                .unwrap_or(fallback_cwd),
            git_branch: summary.and_then(|s| s.git_branch.0),
            account: meta.as_ref().and_then(|m| m.account.clone()),
            model: fallback_model,
            effort: fallback_effort,
            choice_confirmed: false,
            model_confirmed: false,
            permission: meta
                .as_ref()
                .and_then(|m| m.permission.clone())
                .or_else(|| fallback_permission.clone()),
            permission_source: StartPermissionSource::from_meta(
                meta.as_ref().and_then(|m| m.permission_source.as_deref()),
                fallback_permission.is_some(),
            ),
            created_by: meta
                .as_ref()
                .map(|m| m.created_by.clone())
                .unwrap_or(caller_ref),
            report_to: meta
                .as_ref()
                .map(|m| m.report_to.clone())
                .unwrap_or(fallback_report_to),
            duplicate: true,
        }));
    }
    from_answer(answer).map(Json)
}

struct StartSessionCtx {
    state: DriveState,
    caller: AgentsCaller,
    caller_summary: Option<SessionSummary>,
    owned_sessions: Vec<SessionSummary>,
    source: Source,
    resolved_cwd: String,
    initial_prompt: String,
    acp_agent: Option<String>,
    title: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    permission: Option<String>,
    account: AccountPick,
    report_to: String,
    status_receipts: bool,
}

async fn count_active_spawned(
    drive: &crate::Drive,
    caller_ref: &str,
    owned_sessions: &[SessionSummary],
    all_meta: &HashMap<String, AgentSessionMeta>,
) -> usize {
    let owned_by_key: HashMap<String, &SessionSummary> = owned_sessions
        .iter()
        .map(|s| (key_of(s.source, &s.id), s))
        .collect();
    let mut active = 0usize;
    for (session_ref, meta) in all_meta {
        if meta.created_by != caller_ref {
            continue;
        }
        let Some(parsed) = AgentsCaller::parse(session_ref) else {
            continue;
        };
        if drive
            .transcripts
            .is_archived(&drive.paths, parsed.source(), parsed.id())
            .await
        {
            continue;
        }
        let has_resident = drive.providers.has_resident(parsed.source(), parsed.id());
        let listed_active = owned_by_key
            .get(session_ref)
            .is_some_and(|s| s.status != SessionStatus::Idle || s.activity != SessionActivity::Idle);
        if has_resident || listed_active {
            active += 1;
        }
    }
    active
}

/// Select the safe default permission mode when `start_session` omits `permission`.
///
/// - CLI providers (`claude`, `codex`): pick `"auto"` whenever the provider knows it
///   (Claude `--permission-mode auto`, Codex `--sandbox workspace-write` via its `"auto"` mode).
/// - ACP agents: inspect the agent's published non-dangerous modes and pick `"auto"`
///   (e.g. `agy`), falling back to the closest non-dangerous auto-edit mode
///   (`auto-edit` / `accept-edits`), or `None` if the agent publishes none so it runs
///   under its own safe built-in default.
///
/// Never reads `composer_prefs.defaults`, so a dangerous or restrictive UI default
/// (e.g. `bypassPermissions`, `danger-full-access`, `plan`) can never silently alter
/// an agent-spawned session (#563).
async fn default_start_permission(drive: &crate::Drive, source: Source, acp_agent: Option<&str>) -> Option<String> {
    let models = drive.providers.models(source)?;
    if let Some(agent) = acp_agent {
        let query = droppen_provider::models::ModelsQuery {
            source,
            account_id: None,
            acp_agent: Some(agent.to_string()),
        };
        let list = models.list(&query).await.ok()?;
        let modes = list.permissions.0?;
        let safe_modes: Vec<&str> = modes
            .iter()
            .map(|m| m.id.as_str())
            .filter(|id| {
                !id.is_empty()
                    && droppen_provider::models::valid_permission(id)
                    && !crate::composer_prefs::is_dangerous(id)
            })
            .collect();
        if let Some(exact) = safe_modes.iter().find(|id| id.eq_ignore_ascii_case("auto")) {
            return Some((*exact).to_string());
        }
        const FALLBACK_AUTO_MODES: [&str; 4] = ["auto-edit", "autoedit", "accept-edits", "acceptedits"];
        for candidate in FALLBACK_AUTO_MODES {
            if let Some(matched) = safe_modes.iter().find(|id| id.eq_ignore_ascii_case(candidate)) {
                return Some((*matched).to_string());
            }
        }
        return None;
    }
    models
        .permission_is_known("auto")
        .then(|| "auto".to_string())
}

/// The model a `start_session` that names none starts with on a CLI source:
/// New Session's stored default for it, when the CLI would take it. Also what
/// `list_accounts` places its defaults with, so that both name one login.
async fn ui_default_model(drive: &crate::Drive, source: Source) -> Option<String> {
    let rule = drive.providers.model_rule(source);
    drive
        .composer
        .read()
        .await
        .defaults
        .get(source.as_str())
        .and_then(|d| d.model.0.clone())
        .filter(|m| !m.is_empty() && rule.admits(m))
}

async fn execute_start_session(
    ctx: StartSessionCtx,
    qid: Option<String>,
) -> Result<StartAgentSessionResponse, ApiError> {
    let drive = &ctx.state.drive;
    let caller_ref = ctx.caller.key();

    // Full-featured parity with Droppen's New Session UI: any valid permission
    // mode (including dangerous modes) is accepted when explicitly provided.
    // Omitted model/effort inherit the UI's stored composer defaults for CLI
    // sources; omitted permission defaults to the provider's safe `auto` mode
    // (never inheriting stored UI defaults, dangerous or otherwise, #563).
    let model_rule = drive.providers.model_rule(ctx.source);
    let ui_default = if ctx.acp_agent.is_none() {
        drive.composer.read().await.defaults.get(ctx.source.as_str()).cloned()
    } else {
        None
    };
    let effective_model = match ctx.model {
        Some(model) => Some(model),
        None if ctx.acp_agent.is_none() => ui_default_model(drive, ctx.source).await,
        None => None,
    };
    let effective_effort = ctx.effort.or_else(|| {
        ui_default
            .as_ref()
            .and_then(|d| d.effort.0.clone())
            .filter(|e| !e.is_empty() && validate_flags(model_rule, None, Some(e), None).is_ok())
    });
    let (effective_permission, permission_source) = match ctx.permission {
        Some(explicit) => (Some(explicit), StartPermissionSource::Explicit),
        None => (
            default_start_permission(drive, ctx.source, ctx.acp_agent.as_deref()).await,
            StartPermissionSource::Default,
        ),
    };

    let all_meta = store::all_meta(&drive.paths);
    let active_created = count_active_spawned(drive, &caller_ref, &ctx.owned_sessions, &all_meta).await;
    let limits = drive.agents.limits();

    let mut reservation = drive
        .agents
        .reserve_start(&caller_ref, active_created, Instant::now())
        .map_err(|err| match err {
            ThrottleError::StartRateLimited => ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                format!(
                    "start_session hourly limit ({}/hour) reached",
                    limits.max_starts_per_hour.unwrap_or(0)
                ),
            ),
            ThrottleError::ActiveSpawnLimitExceeded => ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                format!(
                    "active spawned session limit ({}) reached",
                    limits.max_active_spawned.unwrap_or(0)
                ),
            ),
            _ => ApiError::new(StatusCode::TOO_MANY_REQUESTS, "start_session rate limit reached"),
        })?;

    // The login is settled before the envelope is written, so that what the
    // session is told, what is recorded and what it starts on are one login.
    // Absent, it is where New Session starts with nothing picked
    // (`RunHost::start_account`, the spawn's own rule), asked here rather than
    // left to the spawn. An ACP agent has no account; `null` asks for none.
    let (account_choice, account) = match (ctx.account, AccountProvider::of(ctx.source)) {
        (AccountPick::Unset, None) => (AccountChoice::Unset, None),
        (AccountPick::Local, None) => (AccountChoice::Local, None),
        (AccountPick::Local, Some(_)) => (AccountChoice::Local, Some(AgentAccount::local())),
        (AccountPick::Account { id, name }, _) => (AccountChoice::Account(id.clone()), Some(AgentAccount { id: Some(id), name })),
        (AccountPick::Unset, Some(provider)) => match drive.injections.host.start_account(provider, effective_model.as_deref()).await {
            Some(id) => {
                let name = drive.accounts.get(&id).await.map_or_else(|| id.clone(), |found| found.label);
                (AccountChoice::Account(id.clone()), Some(AgentAccount { id: Some(id), name }))
            }
            None => (AccountChoice::Local, Some(AgentAccount::local())),
        },
    };

    let caller_meta = store::get_meta(&drive.paths, ctx.caller.source(), ctx.caller.id());
    let from_name = sender_display_name(&drive.paths, &ctx.caller, ctx.caller_summary.as_ref(), caller_meta.as_ref());
    let wrapped = wrap_initial_agent_prompt(
        &caller_ref,
        &from_name,
        &ctx.report_to,
        account.as_ref(),
        effective_permission.as_deref(),
        permission_source.as_str(),
        &ctx.initial_prompt,
    );

    // The login the session runs under: an account's own model is what its
    // CLI runs when none is picked.
    let models_query = droppen_provider::models::ModelsQuery {
        source: ctx.source,
        account_id: account.as_ref().and_then(|account| account.id.clone()),
        acp_agent: ctx.acp_agent.clone(),
    };
    let options = SendOptions {
        model: effective_model.clone(),
        effort: effective_effort.clone(),
        permission: effective_permission.clone(),
        use_default_account: true,
        account: account_choice,
        message_id: qid,
        acp_agent: ctx.acp_agent,
        ..SendOptions::default()
    };

    let id = match drive
        .providers
        .start_new_session(ctx.source, &ctx.resolved_cwd, &wrapped, &options)
        .await
    {
        Ok(id) => {
            reservation.mark_spawned();
            id
        }
        Err(error) => {
            reservation.rollback();
            return Err(spawn_refusal(error, "cannot start session"));
        }
    };
    // The new session's id is known only now, so its opening prompt goes on
    // record after the spawn; a first turn that ends before this is the one
    // `status::adopt` reports, and takes the record with it.
    super::status::note_bus_input(drive, ctx.source, &id, options.message_id.as_deref(), &caller_ref);

    if let Some(ref title) = ctx.title {
        if let Err(error) = drive.titles.set(ctx.source, &id, title).await {
            tracing::warn!(session = %id, %error, "agents: cannot set title on spawned session");
        }
    }
    if let Err(error) = drive
        .composer
        .record_start_choice(
            ctx.source,
            model_rule,
            &id,
            effective_model.as_deref(),
            effective_effort.as_deref(),
            effective_permission.as_deref(),
        )
        .await
    {
        tracing::warn!(session = %id, %error, "agents: cannot record start choices on spawned session");
    }

    // Short bounded poll for Claude CLI's peer `agent_name` (and `git_branch`)
    // so the returned `agentName` is immediately usable for addressing.
    let mut agent_name: Option<String> = None;
    let mut git_branch: Option<String> = None;
    let mut discovered_title: Option<String> = None;
    if drive.providers.capabilities(ctx.source).questions {
        for attempt in 0..AGENT_NAME_POLL_ATTEMPTS {
            if let Some(summary) = drive.transcripts.find_summary(&drive.paths, ctx.source, &id).await {
                if git_branch.is_none() {
                    git_branch = summary.git_branch.0.clone();
                }
                if discovered_title.is_none() && !summary.title.trim().is_empty() {
                    discovered_title = Some(summary.title.clone());
                }
                if let Some(name) = summary.agent_name.filter(|n| !n.is_empty()) {
                    if drive.providers.has_resident(ctx.source, &id) {
                        droppen_sessions::agent_names::observe(&drive.paths, ctx.source, &id, &name);
                    }
                    agent_name = Some(
                        droppen_sessions::agent_names::get(&drive.paths, ctx.source, &id)
                            .and_then(|s| s.primary)
                            .unwrap_or(name),
                    );
                    break;
                }
            }
            if attempt + 1 < AGENT_NAME_POLL_ATTEMPTS {
                tokio::time::sleep(AGENT_NAME_POLL_STEP).await;
            }
        }
    } else if let Some(summary) = drive.transcripts.find_summary(&drive.paths, ctx.source, &id).await {
        git_branch = summary.git_branch.0;
        if !summary.title.trim().is_empty() {
            discovered_title = Some(summary.title);
        }
    }

    let created_at = iso8601(std::time::SystemTime::now());
    let session_ref = key_of(ctx.source, &id);
    // Before the lineage, which is what makes the `reportTo` a watcher, so a
    // turn that ends in between finds both. Only sessions started from here
    // on are watched by default: lineage written before status receipts
    // existed has no such row.
    if ctx.status_receipts {
        super::status::set_receipts(&drive.paths, &session_ref, true);
    }
    store::save_meta(
        &drive.paths,
        ctx.source,
        &id,
        &AgentSessionMeta {
            created_by: caller_ref.clone(),
            report_to: ctx.report_to.clone(),
            created_at,
            cwd: Some(ctx.resolved_cwd.clone()),
            agent_name: agent_name.clone(),
            account: account.clone(),
            permission: effective_permission.clone(),
            permission_source: Some(permission_source.as_str().to_string()),
        },
    );
    reservation.commit();

    let account_note = account
        .as_ref()
        .map(|account| format!(", account={}", account.describe()))
        .unwrap_or_default();
    let account_line = account
        .as_ref()
        .map(|account| format!("account={}\n", account.id.as_deref().unwrap_or(LOCAL_ACCOUNT)))
        .unwrap_or_default();
    let perm_label = effective_permission.as_deref().unwrap_or("default");
    let perm_source = permission_source.as_str();
    let audit_payload = format!(
        "source={}\ncwd={}\npermission={perm_label}\npermission_source={perm_source}\n{account_line}prompt={}",
        ctx.source, ctx.resolved_cwd, ctx.initial_prompt
    );
    store::record_audit(
        &drive.paths,
        &caller_ref,
        "start_session",
        Some(&session_ref),
        None,
        &format!(
            "started {} session in {} (permission={perm_label}, permission_source={perm_source}{account_note})",
            ctx.source, ctx.resolved_cwd
        ),
        None,
        &audit_payload,
    );
    ctx.state.global.request_refresh(Some((ctx.source, &id)));
    drive.agent_status.invalidate();
    // Off the response path: a first turn that hit a limit may wait for the
    // rotation's decision.
    tokio::spawn({
        let (drive, source, id) = (drive.clone(), ctx.source, id.clone());
        async move { super::status::adopt(&drive, source, &id).await }
    });

    // What the session runs on, as its CLI says: an ACP session's own word
    // once its first message set it, else what was picked — accepted, since
    // the start was — and an ACP agent's own default for what was not. Asked
    // last, as it may wait for that first message: a caller that gives up
    // meanwhile loses this answer, not the session's lineage or its record.
    let started_on = match drive.providers.models(ctx.source) {
        Some(models) => models.started_on(&models_query, &id, effective_model.as_deref(), effective_effort.as_deref()).await,
        None => droppen_provider::models::StartedOn::picked(effective_model.as_deref(), effective_effort.as_deref()),
    };

    Ok(StartAgentSessionResponse {
        session_ref,
        source: ctx.source,
        id,
        agent_name,
        title: ctx.title.or(discovered_title),
        cwd: ctx.resolved_cwd,
        git_branch,
        account,
        model: started_on.model,
        effort: started_on.effort,
        choice_confirmed: started_on.confirmed,
        model_confirmed: started_on.model_confirmed,
        permission: effective_permission,
        permission_source,
        created_by: caller_ref,
        report_to: ctx.report_to,
        duplicate: false,
    })
}

/// `GET /api/agents/accounts` — the stored logins `start_session` can name, by id and name only.
pub async fn list_agent_accounts(
    State(state): State<DriveState>,
    caller: AgentsCaller,
) -> Result<Json<ListAgentAccountsResponse>, ApiError> {
    let drive = &state.drive;
    validate_caller(drive, &caller, None).await?;
    let stored = drive.accounts.list().await;
    let mut defaults = BTreeMap::new();
    for provider in [AccountProvider::Claude, AccountProvider::Codex] {
        let model = ui_default_model(drive, provider.source()).await;
        let start = droppen_accounts::rotation::start_for(&drive.accounts, &drive.quota, provider, model.as_deref()).await;
        let account = match start.account_id.0 {
            Some(id) => AgentAccount {
                name: stored
                    .iter()
                    .find(|account| account.id == id)
                    .map_or_else(|| id.clone(), |account| account.label.clone()),
                id: Some(id),
            },
            None => AgentAccount::local(),
        };
        defaults.insert(provider.source().as_str().to_string(), account);
    }
    let accounts = stored
        .into_iter()
        .map(|account| AgentAccountEntry {
            id: account.id,
            name: account.label,
            provider: account.provider,
        })
        .collect();
    Ok(Json(ListAgentAccountsResponse { accounts, defaults }))
}

/// `GET /api/agents/pending` — list pending permission prompts and questions across owned sessions.
pub async fn list_pending(
    State(state): State<DriveState>,
    caller: AgentsCaller,
    ApiQuery(query): ApiQuery<ListPendingQuery>,
) -> Result<Json<ListPendingResponse>, ApiError> {
    let drive = &state.drive;
    let bindings = drive.accounts.session_account_map().await;
    let drivers = drive.providers.driver_states();
    let owned_sessions = drive
        .transcripts
        .list_and_filter(&drive.paths, &bindings, &drivers, None, None, ScopeFilter::Owned)
        .await;

    validate_caller(drive, &caller, Some(&owned_sessions)).await?;

    let eligible: Vec<&SessionSummary> = owned_sessions
        .iter()
        .filter(|s| !is_chat(&drive.paths, s))
        .collect();
    let all_meta = store::all_meta(&drive.paths);

    let target_filter = match query.target.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(target) => {
            let resolved = resolve_target(drive, target, &eligible, &all_meta).await?;
            Some((resolved.source(), resolved.id().to_string()))
        }
        None => None,
    };

    let cwd_prefix = query.cwd.as_deref().map(str::trim).filter(|s| !s.is_empty());

    // Build lookup by session id for all owned non-chat sessions (plus fresh residents in agent-meta).
    struct SessionCtx {
        source: Source,
        id: String,
        agent_name: Option<String>,
        title: String,
        cwd: Option<String>,
    }

    observe_owned_names(drive, &eligible, &all_meta);
    let all_names = droppen_sessions::agent_names::all(&drive.paths);

    let mut by_id: HashMap<String, SessionCtx> = HashMap::new();
    for s in &eligible {
        let k = key_of(s.source, &s.id);
        let meta = all_meta.get(&k);
        by_id.insert(
            s.id.clone(),
            SessionCtx {
                source: s.source,
                id: s.id.clone(),
                agent_name: preferred_agent_name(Some(s), meta, all_names.get(&k)),
                title: s.title.clone(),
                cwd: s.cwd.0.clone().or_else(|| meta.and_then(|m| m.cwd.clone())),
            },
        );
    }
    for (k, meta) in &all_meta {
        let Some(parsed) = AgentsCaller::parse(k) else {
            continue;
        };
        if by_id.contains_key(parsed.id()) {
            continue;
        }
        if meta
            .cwd
            .as_deref()
            .is_some_and(|c| is_chat_path(&drive.paths, Path::new(c)))
        {
            continue;
        }
        if !drive.transcripts.is_archived(&drive.paths, parsed.source(), parsed.id()).await
            && drive.providers.has_resident(parsed.source(), parsed.id())
        {
            by_id.insert(
                parsed.id().to_string(),
                SessionCtx {
                    source: parsed.source(),
                    id: parsed.id().to_string(),
                    agent_name: preferred_agent_name(None, Some(meta), all_names.get(k)),
                    title: k.clone(),
                    cwd: meta.cwd.clone(),
                },
            );
        }
    }

    let matches_filters = |ctx: &SessionCtx| -> bool {
        if let Some((wanted_src, ref wanted_id)) = target_filter {
            if ctx.source != wanted_src || ctx.id != *wanted_id {
                return false;
            }
        }
        if let Some(prefix) = cwd_prefix {
            if !ctx
                .cwd
                .as_deref()
                .is_some_and(|c| Path::new(c).starts_with(Path::new(prefix)))
            {
                return false;
            }
        }
        true
    };

    let mut permissions_out: Vec<PendingAgentPermission> = Vec::new();
    for stored in drive.injections.host.permissions().all_pending() {
        let Some(ctx) = by_id.get(&stored.session_id) else {
            continue;
        };
        if !drive.providers.capabilities(ctx.source).permissions || !matches_filters(ctx) {
            continue;
        }
        let is_self = ctx.source == caller.source() && ctx.id == caller.id();
        permissions_out.push(PendingAgentPermission {
            session_ref: key_of(ctx.source, &ctx.id),
            source: ctx.source,
            id: ctx.id.clone(),
            agent_name: ctx.agent_name.clone(),
            session_title: ctx.title.clone(),
            cwd: ctx.cwd.clone(),
            is_self,
            waiting_since: iso_ms(stored.created_ms),
            request_id: stored.request_id,
            tool_name: stored.tool_name,
            title: stored.title,
            reason: stored.reason,
            input: stored.input,
            options: stored.options,
        });
    }

    let mut questions_out: Vec<PendingAgentQuestion> = Vec::new();
    for stored in drive.injections.host.questions().all_pending() {
        let Some(ctx) = by_id.get(&stored.session_id) else {
            continue;
        };
        if !drive.providers.capabilities(ctx.source).questions || !matches_filters(ctx) {
            continue;
        }
        let wire = stored.wire();
        let is_self = ctx.source == caller.source() && ctx.id == caller.id();
        questions_out.push(PendingAgentQuestion {
            session_ref: key_of(ctx.source, &ctx.id),
            source: ctx.source,
            id: ctx.id.clone(),
            agent_name: ctx.agent_name.clone(),
            title: ctx.title.clone(),
            cwd: ctx.cwd.clone(),
            is_self,
            waiting_since: iso_ms(stored.created_ms),
            request_id: wire.request_id,
            questions: wire.questions,
        });
    }

    let total = permissions_out.len() + questions_out.len();
    Ok(Json(ListPendingResponse {
        permissions: permissions_out,
        questions: questions_out,
        total,
    }))
}

/// `POST /api/agents/permissions/answer` — allow once or deny a pending permission prompt on another session.
pub async fn answer_agent_permission(
    State(state): State<DriveState>,
    caller: AgentsCaller,
    ApiJson(body): ApiJson<AnswerAgentPermissionBody>,
) -> Result<Json<AnswerAgentPermissionResponse>, ApiError> {
    let drive = &state.drive;
    let bindings = drive.accounts.session_account_map().await;
    let drivers = drive.providers.driver_states();
    let owned_sessions = drive
        .transcripts
        .list_and_filter(&drive.paths, &bindings, &drivers, None, None, ScopeFilter::Owned)
        .await;

    let caller_summary = validate_caller(drive, &caller, Some(&owned_sessions)).await?;

    let reason = validate_reason(&body.reason)?;
    let request_id = body.request_id.trim();
    if request_id.is_empty() {
        return Err(ApiError::bad_request("requestId is required"));
    }

    let decision = match body.decision.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some("allow") => Some(true),
        Some("deny") => Some(false),
        Some(other) => {
            return Err(ApiError::bad_request(format!(
                "invalid decision '{other}'; expected 'allow' or 'deny'"
            )))
        }
        None => None,
    };
    let option_id = body
        .option_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if decision.is_none() && option_id.is_none() {
        return Err(ApiError::bad_request("either decision ('allow'|'deny') or optionId is required"));
    }

    let eligible: Vec<&SessionSummary> = owned_sessions
        .iter()
        .filter(|s| !is_chat(&drive.paths, s))
        .collect();
    let all_meta = store::all_meta(&drive.paths);
    let resolved = resolve_target(drive, &body.target, &eligible, &all_meta).await?;
    let target_source = resolved.source();
    let target_id = resolved.id().to_string();
    let target_ref = resolved.key();
    let caller_ref = caller.key();

    if target_source == caller.source() && target_id == caller.id() {
        return Err(ApiError::bad_request(
            "agents cannot answer permission prompts for their own session",
        ));
    }
    if !drive.providers.capabilities(target_source).permissions {
        return Err(ApiError::not_found("no such permission prompt"));
    }

    let perm_store = drive.injections.host.permissions().clone();
    let stored = perm_store
        .get(request_id)
        .filter(|stored| stored.session_id == target_id)
        .ok_or_else(|| ApiError::not_found("no such permission prompt"))?;
    if stored.state != PermissionState::Pending {
        return Err(permission_already_settled(stored.wire()));
    }

    // Strict guardrail: ONLY AllowOnce, RejectOnce, or Cancel are permitted.
    let (is_allow, selected_option_id): (bool, Option<String>) = if let Some(ref wanted_id) = option_id {
        let Some(opt) = stored.options.iter().find(|opt| opt.id == *wanted_id) else {
            return Err(ApiError::bad_request(format!("unknown permission option: {wanted_id}")));
        };
        match opt.kind {
            PermissionOptionKind::AllowOnce => {
                if decision == Some(false) {
                    return Err(ApiError::bad_request("decision 'deny' conflicts with an allow optionId"));
                }
                (true, Some(opt.id.clone()))
            }
            PermissionOptionKind::RejectOnce => {
                if decision == Some(true) {
                    return Err(ApiError::bad_request("decision 'allow' conflicts with a reject optionId"));
                }
                (false, Some(opt.id.clone()))
            }
            PermissionOptionKind::AllowAlways | PermissionOptionKind::RejectAlways | PermissionOptionKind::Other => {
                return Err(ApiError::bad_request(
                    "agents may only allow once or deny; persistent rules are forbidden",
                ));
            }
        }
    } else if decision == Some(true) {
        let Some(opt) = stored
            .options
            .iter()
            .find(|opt| opt.kind == PermissionOptionKind::AllowOnce)
        else {
            return Err(ApiError::bad_request(
                "no single-use allow option available for this prompt",
            ));
        };
        (true, Some(opt.id.clone()))
    } else {
        let reject_id = stored
            .options
            .iter()
            .find(|opt| opt.kind == PermissionOptionKind::RejectOnce)
            .map(|opt| opt.id.clone());
        (false, reject_id)
    };

    let answer_cap = drive.agents.limits().max_answers_per_minute.unwrap_or(0);
    let reservation = drive
        .agents
        .reserve_answer(&caller_ref, Instant::now())
        .map_err(|_| {
            ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                format!("agent answer rate limit ({answer_cap}/minute) reached"),
            )
        })?;

    let from_name = sender_display_name(&drive.paths, &caller, caller_summary.as_ref(), all_meta.get(&caller_ref));
    let by = format!("agent:{from_name} ({caller_ref})");

    let reply = if is_allow {
        PermissionReply::Select(selected_option_id.expect("AllowOnce always has an option id"))
    } else {
        let tool = stored
            .tool_name
            .as_deref()
            .filter(|t| !t.is_empty())
            .unwrap_or("this tool");
        let deny_msg = format!("Permission for {tool} denied by agent {from_name} ({caller_ref}): {reason}");
        PermissionReply::DenyWithReason {
            option_id: selected_option_id,
            reason: deny_msg,
        }
    };

    let outcome = drive
        .providers
        .respond_permission(target_source, &target_id, request_id, reply, Some(by.clone()))
        .await;

    let permission = match outcome {
        PermissionOutcome::Delivered(permission) => {
            reservation.commit();
            super::status::note_bus_input(drive, target_source, &target_id, None, &caller_ref);
            permission
        }
        PermissionOutcome::Resolved(permission) => {
            reservation.rollback();
            return Err(permission_already_settled(permission));
        }
        PermissionOutcome::Invalid(why) => {
            reservation.rollback();
            return Err(ApiError::bad_request(why));
        }
        PermissionOutcome::NotReady => {
            reservation.rollback();
            return Err(ApiError::conflict(
                "the session is still reconnecting after a server restart; try again in a moment",
            ));
        }
        PermissionOutcome::Unreachable => {
            reservation.rollback();
            return Err(ApiError::conflict(
                "the permission response could not be written to the agent; the prompt is still open",
            ));
        }
        PermissionOutcome::Unknown | PermissionOutcome::NoResident => {
            reservation.rollback();
            perm_store.close(request_id, PermissionState::Cancelled, permissions::now_ms());
            return match perm_store.get(request_id) {
                Some(current) => Err(permission_already_settled(current.wire())),
                None => Err(ApiError::not_found("no such permission prompt")),
            };
        }
    };

    // Intentionally do NOT call `drive.agents.reset_hops(...)`: only human interaction resets hops.
    drive.injections.host.announce(target_source, &target_id);
    state.global.request_refresh(Some((target_source, &target_id)));

    let action_word = if is_allow { "allow_once" } else { "deny" };
    store::record_audit(
        &drive.paths,
        &caller_ref,
        "answer_permission",
        Some(&target_ref),
        Some(request_id),
        &format!(
            "{action_word} permission '{}' (tool: {})",
            stored.title,
            stored.tool_name.as_deref().unwrap_or("-")
        ),
        Some(&reason),
        &format!("{action_word}:{request_id}:{reason}"),
    );

    Ok(Json(AnswerAgentPermissionResponse {
        target: target_ref,
        permission,
        answered_by: by,
    }))
}

/// `POST /api/agents/questions/answer` — answer a pending `AskUserQuestion` on another session.
pub async fn answer_agent_question(
    State(state): State<DriveState>,
    caller: AgentsCaller,
    ApiJson(body): ApiJson<AnswerAgentQuestionBody>,
) -> Result<Json<AnswerAgentQuestionResponse>, ApiError> {
    let drive = &state.drive;
    let bindings = drive.accounts.session_account_map().await;
    let drivers = drive.providers.driver_states();
    let owned_sessions = drive
        .transcripts
        .list_and_filter(&drive.paths, &bindings, &drivers, None, None, ScopeFilter::Owned)
        .await;

    let caller_summary = validate_caller(drive, &caller, Some(&owned_sessions)).await?;

    let reason = validate_reason(&body.reason)?;
    let request_id = body.request_id.trim();
    if request_id.is_empty() {
        return Err(ApiError::bad_request("requestId is required"));
    }

    let raw_answer = Answer {
        answers: body
            .answers
            .unwrap_or_default()
            .into_iter()
            .map(|(question, value)| (question, value.joined()))
            .filter(|(_, value)| !value.is_empty())
            .collect(),
        notes: body
            .notes
            .unwrap_or_default()
            .into_iter()
            .map(|(question, note)| (question, note.trim().to_string()))
            .filter(|(_, note)| !note.is_empty())
            .collect::<BTreeMap<_, _>>(),
        response: body
            .response
            .map(|r| r.trim().to_string())
            .filter(|r| !r.is_empty()),
    };
    questions::check_answer_size(&raw_answer).map_err(ApiError::bad_request)?;

    let eligible: Vec<&SessionSummary> = owned_sessions
        .iter()
        .filter(|s| !is_chat(&drive.paths, s))
        .collect();
    let all_meta = store::all_meta(&drive.paths);
    let resolved = resolve_target(drive, &body.target, &eligible, &all_meta).await?;
    let target_source = resolved.source();
    let target_id = resolved.id().to_string();
    let target_ref = resolved.key();
    let caller_ref = caller.key();

    if target_source == caller.source() && target_id == caller.id() {
        return Err(ApiError::bad_request(
            "agents cannot answer questions for their own session",
        ));
    }
    if !drive.providers.capabilities(target_source).questions {
        return Err(ApiError::not_found("no such question"));
    }

    let q_store = drive.injections.host.questions().clone();
    let stored = q_store
        .get(request_id)
        .filter(|stored| stored.session_id == target_id)
        .ok_or_else(|| ApiError::not_found("no such question"))?;
    // Validate the caller's own answer BEFORE injecting the attribution line so
    // an empty answer cannot pass solely on the attribution text.
    questions::check_answer(&stored.questions, &raw_answer).map_err(ApiError::bad_request)?;
    if stored.state != QuestionState::Pending {
        return Err(already_settled(stored.wire()));
    }

    let from_name = sender_display_name(&drive.paths, &caller, caller_summary.as_ref(), all_meta.get(&caller_ref));
    let attribution = format!("[由 {from_name} ({caller_ref}) 代答：{reason}]");
    let mut delivered_answer = raw_answer;
    delivered_answer.response = Some(match delivered_answer.response {
        Some(existing) => format!("{existing}\n{attribution}"),
        None => attribution,
    });
    questions::check_answer_size(&delivered_answer).map_err(ApiError::bad_request)?;

    let answer_cap = drive.agents.limits().max_answers_per_minute.unwrap_or(0);
    let reservation = drive
        .agents
        .reserve_answer(&caller_ref, Instant::now())
        .map_err(|_| {
            ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                format!("agent answer rate limit ({answer_cap}/minute) reached"),
            )
        })?;

    let by = format!("agent:{from_name} ({caller_ref})");
    let outcome = drive
        .providers
        .answer_question(
            target_source,
            &target_id,
            request_id,
            Reply::Answer(delivered_answer.clone()),
            Some(by.clone()),
        )
        .await;

    let question = match outcome {
        AnswerOutcome::Delivered(question) => {
            reservation.commit();
            super::status::note_bus_input(drive, target_source, &target_id, None, &caller_ref);
            question
        }
        AnswerOutcome::Resolved(question) => {
            reservation.rollback();
            return Err(already_settled(question));
        }
        AnswerOutcome::Invalid(why) => {
            reservation.rollback();
            return Err(ApiError::bad_request(why));
        }
        AnswerOutcome::NotReady => {
            reservation.rollback();
            return Err(ApiError::conflict(
                "the session is still reconnecting after a server restart; try again in a moment",
            ));
        }
        AnswerOutcome::Unreachable => {
            reservation.rollback();
            return Err(ApiError::conflict(
                "the answer could not be written to the CLI; the question is still open",
            ));
        }
        AnswerOutcome::Unknown | AnswerOutcome::NoResident => {
            reservation.rollback();
            q_store.close(request_id, QuestionState::Expired, questions::now_ms());
            return match q_store.get(request_id) {
                Some(current) => Err(already_settled(current.wire())),
                None => Err(ApiError::not_found("no such question")),
            };
        }
    };

    // Intentionally do NOT call `drive.agents.reset_hops(...)`: only human interaction resets hops.
    drive.injections.host.announce(target_source, &target_id);
    state.global.request_refresh(Some((target_source, &target_id)));

    let content_payload = serde_json::to_string(&delivered_answer).unwrap_or_default();
    store::record_audit(
        &drive.paths,
        &caller_ref,
        "answer_question",
        Some(&target_ref),
        Some(request_id),
        &format!("answered question '{}'", questions::headline(&stored.questions)),
        Some(&reason),
        &content_payload,
    );

    Ok(Json(AnswerAgentQuestionResponse {
        target: target_ref,
        question,
        answered_by: by,
    }))
}

#[cfg(not(test))]
const FORCE_ARCHIVE_SETTLE_ATTEMPTS: usize = 20;
#[cfg(not(test))]
const FORCE_ARCHIVE_SETTLE_STEP: Duration = Duration::from_millis(50);
#[cfg(test)]
const FORCE_ARCHIVE_SETTLE_ATTEMPTS: usize = 2;
#[cfg(test)]
const FORCE_ARCHIVE_SETTLE_STEP: Duration = Duration::from_millis(5);

#[cfg(test)]
type ArchiveTaskDoneWaiters =
    std::sync::Mutex<HashMap<(std::path::PathBuf, String), tokio::sync::oneshot::Sender<()>>>;

#[cfg(test)]
static ARCHIVE_TASK_DONE_WAITERS: std::sync::OnceLock<ArchiveTaskDoneWaiters> = std::sync::OnceLock::new();

#[cfg(test)]
fn register_archive_task_done_waiter(
    home: &std::path::Path,
    target_ref: &str,
) -> tokio::sync::oneshot::Receiver<()> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    ARCHIVE_TASK_DONE_WAITERS
        .get_or_init(|| std::sync::Mutex::new(HashMap::new()))
        .lock()
        .expect("archive task done waiters poisoned")
        .insert((home.to_path_buf(), target_ref.to_string()), tx);
    rx
}

#[cfg(test)]
struct ArchiveTaskDoneGuard {
    home: std::path::PathBuf,
    target_ref: String,
}

#[cfg(test)]
impl Drop for ArchiveTaskDoneGuard {
    fn drop(&mut self) {
        if let Some(map) = ARCHIVE_TASK_DONE_WAITERS.get() {
            if let Ok(mut guard) = map.lock() {
                if let Some(tx) = guard.remove(&(self.home.clone(), self.target_ref.clone())) {
                    let _ = tx.send(());
                }
            }
        }
    }
}

/// `POST /api/agents/sessions/archive` — archive any owned non-chat session.
///
/// Mirrors the UI's `POST /api/sessions/{source}/{id}/archive` path. Refuses
/// self-archiving (`400`) and refuses busy sessions or sessions with pending
/// permissions/questions (`409`) unless `force: true` is passed (in which case
/// any active turn is interrupted and unsteered queued messages are cleared
/// before calling the provider's archive hook).
pub async fn archive_agent_session(
    State(state): State<DriveState>,
    caller: AgentsCaller,
    ApiJson(body): ApiJson<ArchiveAgentSessionBody>,
) -> Result<Json<ArchiveAgentSessionResponse>, ApiError> {
    let drive = &state.drive;
    let bindings = drive.accounts.session_account_map().await;
    let drivers = drive.providers.driver_states();
    let owned_sessions = drive
        .transcripts
        .list_and_filter(&drive.paths, &bindings, &drivers, None, None, ScopeFilter::Owned)
        .await;

    validate_caller(drive, &caller, Some(&owned_sessions)).await?;
    let reason = validate_reason(&body.reason)?;

    let eligible_targets: Vec<&SessionSummary> = owned_sessions.iter().filter(|s| !is_chat(&drive.paths, s)).collect();
    let all_meta = store::all_meta(&drive.paths);
    let resolved = resolve_target(drive, &body.target, &eligible_targets, &all_meta).await?;
    let target_source = resolved.source();
    let target_id = resolved.id().to_string();
    let target_ref = resolved.key();
    let caller_ref = caller.key();

    if target_source == caller.source() && target_id == caller.id() {
        return Err(ApiError::bad_request("cannot archive your own session"));
    }

    let resident = drive.providers.resident_info(target_source, &target_id);
    let summary_busy = matches!(
        &resolved,
        ResolvedTarget::Summary(s)
            if s.status == SessionStatus::Running
                || matches!(s.activity, SessionActivity::Working | SessionActivity::Queued)
    );
    // Delegate busy checking to the provider's driver ONLY when a live local
    // resident exists for this session; non-resident busy sessions (such as an
    // adopted legacy one-shot run or a terminal `--resume` session) and
    // non-delegating providers keep the route-level pre-check.
    let delegate_busy_check =
        !body.force && resident.is_some() && drive.providers.archive_checks_busy(target_source);

    if !body.force && !delegate_busy_check {
        if let Some(err) = check_agent_archive_busy(
            drive,
            target_source,
            &target_id,
            &target_ref,
            summary_busy,
            resident.as_ref(),
        ) {
            return Err(err);
        }
    }

    // Detach archive execution + post-archive cleanup + status flush + audit
    // logging so an HTTP/MCP caller disconnecting mid-retirement never leaves
    // an archived session without its `agent_audit_log` entry (while refused
    // archives still write no audit entry).
    let force = body.force;
    let task = tokio::spawn(async move {
        #[cfg(test)]
        let _done_guard = ArchiveTaskDoneGuard {
            home: state.drive.paths.home.clone(),
            target_ref: target_ref.clone(),
        };
        let drive = &state.drive;
        let mut interrupted = false;
        if force {
            drive.agent_status.archiving(&target_ref, &caller_ref);
            interrupted = drive.providers.interrupt(target_source, &target_id);
            if let Some(info) = drive.providers.resident_info(target_source, &target_id) {
                for msg in info.queued_messages.iter().filter(|m| !m.steered) {
                    let _ = drive
                        .providers
                        .drop_queued_message(target_source, &target_id, &msg.id)
                        .await;
                }
            }
            if interrupted {
                for _ in 0..FORCE_ARCHIVE_SETTLE_ATTEMPTS {
                    if !drive.providers.is_running(target_source, &target_id) {
                        break;
                    }
                    tokio::time::sleep(FORCE_ARCHIVE_SETTLE_STEP).await;
                }
            }
        }

        let cleanup = match drive.providers.archive_checked(target_source, &target_id).await {
            Ok(cleanup) => cleanup,
            Err(droppen_provider::ArchiveRefusal::Busy(msg)) if delegate_busy_check => {
                return Err(format_delegated_agent_busy_error(
                    drive,
                    target_source,
                    &target_id,
                    &target_ref,
                    summary_busy,
                    msg,
                ));
            }
            Err(err) => return Err(ApiError::conflict(err.into_message())),
        };
        droppen_sessions::chat_delivery::prune_session(&drive.paths, target_source, &target_id);
        super::status::archived(drive, &target_ref).await;

        let mut audit_payload = format!(
            "target={target_ref}\nforce={force}\ninterrupted={interrupted}\nreason={reason}"
        );
        if !cleanup.cancelled_scheduled_tasks.is_empty() {
            audit_payload.push_str(&format!(
                "\ncancelled_scheduled_tasks={}",
                cleanup.cancelled_scheduled_tasks.join(", ")
            ));
        }
        if !cleanup.terminated_children.is_empty() {
            audit_payload.push_str(&format!(
                "\nterminated_children={}",
                cleanup.terminated_children.join("; ")
            ));
        }
        if !cleanup.surviving_children.is_empty() {
            audit_payload.push_str(&format!(
                "\nsurviving_children={}",
                cleanup.surviving_children.join("; ")
            ));
        }
        if let Some(force_killed) = cleanup.force_killed.as_deref() {
            audit_payload.push_str(&format!("\nforce_killed={force_killed}"));
        }
        store::record_audit(
            &drive.paths,
            &caller_ref,
            "archive_session",
            Some(&target_ref),
            None,
            &format!(
                "archived session (force={force}, interrupted={interrupted}, cancelled_scheduled={}, terminated_children={}, surviving_children={}, force_killed={})",
                cleanup.cancelled_scheduled_tasks.len(),
                cleanup.terminated_children.len(),
                cleanup.surviving_children.len(),
                cleanup.force_killed.as_deref().unwrap_or("none"),
            ),
            Some(&reason),
            &audit_payload,
        );
        state.global.request_refresh(None);
        tracing::info!(
            caller = %caller_ref,
            target = %target_ref,
            force,
            interrupted,
            cancelled_scheduled = cleanup.cancelled_scheduled_tasks.len(),
            terminated_children = cleanup.terminated_children.len(),
            surviving_children = cleanup.surviving_children.len(),
            force_killed = ?cleanup.force_killed,
            "agents: archived session"
        );

        Ok(Json(ArchiveAgentSessionResponse {
            archived: true,
            target: target_ref,
            force,
            interrupted,
            cancelled_scheduled_tasks: cleanup.cancelled_scheduled_tasks,
            terminated_children: cleanup.terminated_children,
            surviving_children: cleanup.surviving_children,
            force_killed: cleanup.force_killed,
        }))
    });

    task.await
        .map_err(|_| ApiError::internal("archive session task failed"))?
}

fn check_agent_archive_busy(
    drive: &crate::Drive,
    target_source: Source,
    target_id: &str,
    target_ref: &str,
    summary_busy: bool,
    resident: Option<&droppen_sessions::ResidentInfo>,
) -> Option<ApiError> {
    let queued_count = resident.map_or(0, |r| r.queued as usize);
    let running = drive.providers.is_running(target_source, target_id) || summary_busy;
    let caps = drive.providers.capabilities(target_source);
    let pending_permissions = if caps.permissions {
        drive.injections.host.permissions().pending_for(target_id).len()
    } else {
        0
    };
    let pending_questions = if caps.questions {
        drive.injections.host.questions().pending_for(target_id).len()
    } else {
        0
    };
    let is_busy = running || queued_count > 0 || pending_permissions > 0 || pending_questions > 0;
    is_busy.then(|| {
        ApiError::conflict(format!(
            "target session {target_ref} is busy (running={running}, queued={queued_count}, pendingPermissions={pending_permissions}, pendingQuestions={pending_questions}); pass force=true to interrupt and archive"
        ))
    })
}

fn format_delegated_agent_busy_error(
    drive: &crate::Drive,
    target_source: Source,
    target_id: &str,
    target_ref: &str,
    summary_busy: bool,
    provider_msg: String,
) -> ApiError {
    let resident = drive.providers.resident_info(target_source, target_id);
    let queued_count = resident.as_ref().map_or(0, |r| r.queued as usize);
    let has_background = resident
        .as_ref()
        .is_some_and(|r| r.background > 0 || r.awaiting_background);
    let caps = drive.providers.capabilities(target_source);
    let pending_permissions = if caps.permissions {
        drive.injections.host.permissions().pending_for(target_id).len()
    } else {
        0
    };
    let pending_questions = if caps.questions {
        drive.injections.host.questions().pending_for(target_id).len()
    } else {
        0
    };
    let mut running = drive.providers.is_running(target_source, target_id)
        || resident
            .as_ref()
            .is_some_and(|r| r.phase != droppen_sessions::ResidentPhase::Idle)
        || summary_busy;
    // Background-only refusal matches main: `force=true` does not stop tracked
    // background tasks, so preserve the provider's explanation rather than
    // suggesting `force=true`.
    if !running && queued_count == 0 && pending_permissions == 0 && pending_questions == 0 {
        if has_background {
            return ApiError::conflict(provider_msg);
        }
        running = true;
    }
    ApiError::conflict(format!(
        "target session {target_ref} is busy (running={running}, queued={queued_count}, pendingPermissions={pending_permissions}, pendingQuestions={pending_questions}); pass force=true to interrupt and archive"
    ))
}

/// Resolve an archived owned target by `<source>/<id>`, `agentName`, or `@agentName`.
fn resolve_archived_target(
    raw: &str,
    archived: &[SessionSummary],
    all_meta: &HashMap<String, AgentSessionMeta>,
    all_names: &HashMap<String, droppen_sessions::agent_names::StoredAgentNames>,
) -> Result<(Source, String), ApiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ApiError::bad_request("target is required"));
    }
    if let Some(parsed) = AgentsCaller::parse(trimmed) {
        if let Some(found) = archived
            .iter()
            .find(|s| s.source == parsed.source() && s.id == parsed.id())
        {
            return Ok((found.source, found.id.clone()));
        }
        return Err(ApiError::not_found(format!(
            "archived session not found: {trimmed}"
        )));
    }

    let name = trimmed.strip_prefix('@').unwrap_or(trimmed);
    if name.is_empty() {
        return Err(ApiError::bad_request("target is required"));
    }

    // Tier 1: canonical stable name (`unique canonical hit > unique live hit > 409`).
    let mut matches: Vec<(Source, String)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for s in archived {
        let key = key_of(s.source, &s.id);
        let stable = all_names
            .get(&key)
            .and_then(|stored| stored.primary())
            .or_else(|| all_meta.get(&key).and_then(|m| m.agent_name.as_deref()).filter(|n| !n.is_empty()));
        if stable == Some(name) && seen.insert(key) {
            matches.push((s.source, s.id.clone()));
        }
    }
    match matches.len() {
        1 => return Ok(matches.into_iter().next().expect("one archived canonical match")),
        n if n > 1 => {
            let mut refs: Vec<String> = matches.iter().map(|(s, id)| key_of(*s, id)).collect();
            refs.sort();
            return Err(ApiError::conflict(format!(
                "multiple archived sessions share agent name '{name}'; specify one of: {}",
                refs.join(", ")
            )));
        }
        _ => {}
    }

    // Tier 2: live name fallback only when no session (active or archived)
    // owns `name` canonically.
    let mut live_matches: Vec<(Source, String)> = Vec::new();
    let mut live_seen: HashSet<String> = HashSet::new();
    for s in archived {
        if s.agent_name.as_deref() == Some(name) {
            let key = key_of(s.source, &s.id);
            let claimed_by_other = all_names
                .iter()
                .any(|(other_k, stored)| other_k != &key && stored.primary() == Some(name))
                || all_meta.iter().any(|(other_k, meta)| {
                    other_k != &key
                        && !all_names.contains_key(other_k)
                        && meta.agent_name.as_deref() == Some(name)
                });
            if claimed_by_other {
                continue;
            }
            if live_seen.insert(key) {
                live_matches.push((s.source, s.id.clone()));
            }
        }
    }
    match live_matches.len() {
        1 => Ok(live_matches.into_iter().next().expect("one archived live match")),
        0 => Err(ApiError::not_found(format!(
            "archived agent not found: {trimmed}"
        ))),
        _ => {
            let mut refs: Vec<String> = live_matches.iter().map(|(s, id)| key_of(*s, id)).collect();
            refs.sort();
            Err(ApiError::conflict(format!(
                "multiple archived sessions share agent name '{name}'; specify one of: {}",
                refs.join(", ")
            )))
        }
    }
}

/// `POST /api/agents/sessions/unarchive` — restore an archived owned non-chat session.
pub async fn unarchive_agent_session(
    State(state): State<DriveState>,
    caller: AgentsCaller,
    ApiJson(body): ApiJson<UnarchiveAgentSessionBody>,
) -> Result<Json<UnarchiveAgentSessionResponse>, ApiError> {
    let drive = &state.drive;
    let bindings = drive.accounts.session_account_map().await;
    let drivers = drive.providers.driver_states();
    let owned_sessions = drive
        .transcripts
        .list_and_filter(&drive.paths, &bindings, &drivers, None, None, ScopeFilter::Owned)
        .await;

    validate_caller(drive, &caller, Some(&owned_sessions)).await?;

    let reason = body
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(ref r) = reason {
        if r.chars().count() > MAX_REASON_CHARS {
            return Err(ApiError::bad_request(format!(
                "reason exceeds the {MAX_REASON_CHARS} character limit"
            )));
        }
    }

    let archived_owned: Vec<SessionSummary> = drive
        .transcripts
        .list_archived(&drive.paths, &bindings, None, ScopeFilter::Owned)
        .await
        .into_iter()
        .filter(|s| !is_chat(&drive.paths, s))
        .collect();
    let all_meta = store::all_meta(&drive.paths);
    let all_names = droppen_sessions::agent_names::all(&drive.paths);

    let (target_source, target_id) = match resolve_archived_target(&body.target, &archived_owned, &all_meta, &all_names) {
        Ok(found) => found,
        Err(err) => {
            if let Some(parsed) = AgentsCaller::parse(body.target.trim()) {
                let is_active_owned = owned_sessions
                    .iter()
                    .any(|s| s.source == parsed.source() && s.id == parsed.id() && !is_chat(&drive.paths, s));
                if is_active_owned {
                    return Err(ApiError::conflict(format!(
                        "session {} is not archived",
                        parsed.key()
                    )));
                }
            }
            return Err(err);
        }
    };
    let target_ref = key_of(target_source, &target_id);
    let caller_ref = caller.key();

    drive
        .providers
        .unarchive(target_source, &target_id)
        .await
        .map_err(ApiError::conflict)?;

    let audit_payload = format!(
        "target={target_ref}\nreason={}",
        reason.as_deref().unwrap_or("")
    );
    store::record_audit(
        &drive.paths,
        &caller_ref,
        "unarchive_session",
        Some(&target_ref),
        None,
        "unarchived session",
        reason.as_deref(),
        &audit_payload,
    );
    state.global.request_refresh(None);
    tracing::info!(caller = %caller_ref, target = %target_ref, "agents: unarchived session");

    Ok(Json(UnarchiveAgentSessionResponse {
        unarchived: true,
        target: target_ref,
    }))
}

#[cfg(test)]
mod tests;
