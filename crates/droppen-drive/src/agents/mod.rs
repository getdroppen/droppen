//! Local session-to-session agent bus (`droppen mcp-agents`).
//!
//! Sessions driven by different providers on the same machine — ACP agents such
//! as Antigravity, Claude Code, and Codex — cannot use one provider's private
//! peer socket to talk to another's. Instead, every session is given the same
//! pure-Rust stdio MCP bridge (`droppen mcp-agents`), which speaks to this
//! module over loopback with a stateless, domain-separated capability token
//! (`rha1`). Every peer message goes through the ordinary provider delivery
//! path in a `<cross-session-message>` envelope so it appears in the target's
//! transcript and obeys the same turn queue and stop controls as user input.
//! Droppen itself writes into the same envelope when a watched session stops
//! ([`status`]), so a session waiting on another always hears back.

pub mod bus;
pub mod mcp;
pub mod routes;
pub mod status;
pub mod store;
pub mod token;

pub use bus::{wrap_cross_session_message, wrap_initial_agent_prompt, AgentsBus, AgentsLimits, ThrottleError};
pub use routes::{
    answer_agent_permission, answer_agent_question, archive_agent_session,
    cancel_agent_queued_message, list_agent_accounts, list_agents, list_pending, read_agent_transcript,
    create_agent_schedule, delete_agent_schedule, list_agent_schedule_runs, list_agent_schedules, run_agent_schedule, update_agent_schedule,
    read_agent_transcript_by_target, send_agent_message, start_agent_session,
    unarchive_agent_session, AgentAccountEntry, AgentLiveState, AgentPeer, AgentQueuedMessage, AgentTranscriptItem,
    AnswerAgentPermissionBody, AnswerAgentPermissionResponse, AnswerAgentQuestionBody,
    AnswerAgentQuestionResponse, ArchiveAgentSessionBody, ArchiveAgentSessionResponse,
    CancelQueuedMessageBody, CancelQueuedMessageResponse, ListAgentAccountsResponse, ListAgentsQuery,
    ListAgentsResponse, ListPendingQuery, ListPendingResponse, PendingAgentPermission, PendingAgentQuestion,
    ReadAgentTranscriptByTargetQuery, ReadAgentTranscriptQuery, ReadAgentTranscriptResponse,
    QueuePosition, SendAgentMessageBody, SendAgentMessageResponse, SendDeliveryMode, SendDeliveryStatus,
    StartAgentSessionBody, StartAgentSessionResponse, StartPermissionSource, UnarchiveAgentSessionBody,
    UnarchiveAgentSessionResponse, AGENTS_ACCOUNTS_PATH, AGENTS_LIST_PATH, AGENTS_PENDING_PATH,
    AGENTS_PERMISSIONS_ANSWER_PATH, AGENTS_QUESTIONS_ANSWER_PATH, AGENTS_QUEUE_CANCEL_PATH,
    AGENTS_SEND_PATH, AGENTS_SESSIONS_ARCHIVE_PATH, AGENTS_SESSIONS_PATH,
    AGENTS_SCHEDULES_PATH, AGENTS_SESSIONS_UNARCHIVE_PATH, AGENTS_TRANSCRIPT_PATH, AGENTS_TRANSCRIPT_QUERY_PATH,
};
pub use store::{AgentAccount, AgentSessionMeta};
pub use status::{
    set_agent_status_receipts, subscribe_agent_status, StatusEvent, StatusReceipts, StatusReceiptsBody,
    StatusReceiptsResponse, SubscribeStatusBody, SubscribeStatusResponse, AGENTS_STATUS_RECEIPTS_PATH,
    AGENTS_STATUS_SUBSCRIBE_PATH,
};
pub use token::{
    caller, is_agents_request, mcp_server_for, mint_token_with_secret, pending_mcp_server_for,
    verify_token_with_secret, AgentsCaller, MCP_SERVER_NAME,
};
