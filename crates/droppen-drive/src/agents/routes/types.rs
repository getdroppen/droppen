//! Request and response DTOs for the local agent bus HTTP endpoints.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use droppen_accounts::store::{AccountKind, AccountProvider};
use droppen_http::openapi_ext::double_option;
use droppen_provider::QueueAt;
use droppen_sessions::delivery::{PermissionOption, SessionPermission, SessionQuestion};
use droppen_sessions::util::{ItemKind, QuestionEntry, Role};
use droppen_sessions::{SessionActivity, SessionScope, SessionStatus, Source};

use crate::routes::AnswerValue;

use super::super::store::AgentAccount;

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
    pub(super) const fn as_str(self) -> &'static str {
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
    pub(super) const fn default_queue_position(self) -> QueuePosition {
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
    pub(super) const fn as_str(self) -> &'static str {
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
    pub(super) const fn as_str(self) -> &'static str {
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
    /// Optional caller-scoped key: a send made again under it, for the same
    /// target and message, is answered as the first was, which it waits for
    /// if that is still under way, and delivers nothing twice. A refusal is
    /// not kept, so a send refused under a key can be made again under it.
    /// Absent, `null`, empty or blank, there is no key, as for a start's
    /// ([`StartAgentSessionBody::idempotency_key`]): the send is made once,
    /// and one made again is a message of its own. The MCP client, which
    /// mints a key when none is given, refuses a `null` one instead.
    #[serde(default)]
    pub idempotency_key: Option<String>,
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
    /// `true` when this answers a send made again under its `idempotencyKey`:
    /// it is the first send's answer, and nothing was delivered again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duplicate: Option<bool>,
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
    /// The schedules that still go to the session: their messages, the status
    /// receipts of what they start, or word of their failures. They are left as
    /// they are.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub schedules_targeting_session: Vec<NamedSchedule>,
}

/// A schedule, by what `list_schedules` finds it under.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamedSchedule {
    /// Its id.
    pub id: String,
    /// Its name.
    pub name: String,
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

    pub(super) fn from_meta(raw: Option<&str>, fallback_explicit: bool) -> Self {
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
    #[serde(default, alias = "profile", deserialize_with = "double_option", skip_serializing_if = "Option::is_none")]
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
    /// The CLI it logs in (`claude`, `codex`, or `agy`).
    pub provider: AccountProvider,
    /// How this account authenticates (`local`, `oauth_token`, `native_login`, or `env`).
    pub kind: AccountKind,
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
