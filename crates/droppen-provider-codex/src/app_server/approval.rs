//! Granular MCP approval policy selection, `mcpServer/elicitation/request`
//! filtering against active `mcpToolCall` items, Droppen permission-prompt
//! bridging, and restart reconciliation for Codex App Server sessions.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::sync::oneshot;

use droppen_provider::permissions::{self, PermissionSpec};
use droppen_provider::{InjectError, PermissionOutcome, PermissionReply};
use droppen_sessions::delivery::{PermissionOption, PermissionOptionKind, PermissionState};
use droppen_sessions::Source;

use super::driver::Driver;
use super::protocol::{is_granular_approval_error, reject_request, write, ApprovalPolicy, Response};
use super::{Cmd, CodexRuns};

/// Option id for approving a single Codex MCP tool call (`action: "accept"`).
pub(crate) const CODEX_ALLOW: &str = "allow";
/// Option id for approving a Codex MCP tool call for the current session
/// (`action: "accept"`, `_meta.persist: "session"`).
pub(crate) const CODEX_ALLOW_SESSION: &str = "allow_session";
/// Option id for declining a Codex MCP tool call (`action: "decline"`).
pub(crate) const CODEX_DENY: &str = "deny";

/// Session notice recorded when an older Codex CLI rejects granular MCP
/// approvals and Droppen falls back to `approvalPolicy: "never"`.
pub(super) const GRANULAR_DOWNGRADE_NOTICE: &str =
    "This Codex version does not support MCP approval prompts; MCP tool calls will be rejected in the current permission mode until Codex is upgraded.";

/// One in-flight Codex `mcpToolCall` item observed via `item/started`.
///
/// Persisted in `State` so server restarts preserve active MCP calls for
/// matching subsequent `mcpServer/elicitation/request` prompts against Codex's
/// trusted server/tool/arguments metadata instead of trusting server-forged
/// `_meta` fields.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ActiveMcpToolCall {
    pub(super) item_id: String,
    pub(super) turn_id: String,
    pub(super) server: String,
    pub(super) tool: String,
    #[serde(default)]
    pub(super) arguments: Value,
    /// Whether this `mcpToolCall` item has already consumed its single allowed
    /// approval elicitation. Prevents an MCP server from forging a second
    /// approval card for the same in-flight item after the real approval was
    /// answered and cleared from `pending_permissions`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) approval_seen: bool,
}

/// One live Codex MCP tool-call approval (`mcpServer/elicitation/request` with
/// `_meta.codex_approval_kind == "mcp_tool_call"`) persisted in `State` so a
/// server restart that adopts the surviving app-server can re-surface or finish
/// delivering the decision without losing or hanging the request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct PendingApproval {
    /// Globally unique Droppen permission request id (`codex:{run_id}:{kind}:{id}`).
    pub(super) request_id: String,
    /// Raw JSON-RPC request id echoed verbatim in the response (string or integer).
    pub(super) rpc_id: Value,
    /// Matched `mcpToolCall` item id from `item/started`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) tool_call_id: Option<String>,
    /// Optional Codex turn id correlated with this elicitation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) turn_id: Option<String>,
    /// Formatted `<server>/<tool>` label for badges, `list_pending`, and audit messages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) tool_name: Option<String>,
    /// Short human-readable title shown in the permission card.
    pub(super) title: String,
    /// Optional prompt summary shown under the title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) reason: Option<String>,
    /// Redacted parameter summary shown in the permission card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) input: Option<String>,
    /// Options offered to the user (never includes `persist="always"`).
    pub(super) options: Vec<PermissionOption>,
}

impl PendingApproval {
    pub(super) fn spec(&self, session_id: &str) -> PermissionSpec {
        PermissionSpec {
            request_id: self.request_id.clone(),
            session_id: session_id.to_string(),
            tool_call_id: self.tool_call_id.clone(),
            title: self.title.clone(),
            tool_name: self.tool_name.clone(),
            reason: self.reason.clone(),
            input: self.input.clone(),
            options: self.options.clone(),
        }
    }
}

/// Per-driver approval lifecycle flags (non-persisted runtime state).
pub(super) struct DriverApprovals {
    /// Whether an adopted driver still needs post-replay reconciliation against
    /// `session_permissions` once `link.at() >= link.total()`.
    needs_reconcile: bool,
}

impl DriverApprovals {
    pub(super) fn new(adopted: bool) -> Self {
        Self { needs_reconcile: adopted }
    }
}

/// Whether a Droppen permission mode grants full-access / bypass-all semantics
/// (which must keep `approvalPolicy: "never"` so Codex auto-approves MCP tools).
pub(super) fn is_full_access_permission(permission: Option<&str>, chat: bool) -> bool {
    !chat && matches!(permission, Some("full-access" | "danger-full-access" | "bypass-all"))
}

/// Whether a serialized Codex `sandboxPolicy` or thread `sandbox` JSON value
/// represents `dangerFullAccess` / `danger-full-access`.
pub(super) fn is_danger_full_access_policy(value: &Value) -> bool {
    let kind = value.get("type").and_then(Value::as_str).or_else(|| value.as_str());
    matches!(kind, Some("dangerFullAccess" | "danger-full-access"))
}

/// Effective `approvalPolicy` for `thread/start`, `thread/resume`, or `turn/start`.
pub(super) fn approval_policy_for_permission(
    permission: Option<&str>,
    chat: bool,
    granular_supported: bool,
) -> ApprovalPolicy {
    if !granular_supported || is_full_access_permission(permission, chat) {
        ApprovalPolicy::Never
    } else {
        ApprovalPolicy::mcp_only()
    }
}

/// Effective `approvalPolicy` for a `turn/start` payload, combining process
/// capability (`granular_supported`), the turn's explicit `sandboxPolicy`, and
/// the thread's remembered `sandboxPolicy`.
pub(super) fn resolve_turn_approval_policy(
    granular_supported: bool,
    turn_params: &Value,
    thread_settings: &Value,
) -> ApprovalPolicy {
    if !granular_supported {
        return ApprovalPolicy::Never;
    }
    let effective_sandbox = turn_params
        .get("sandboxPolicy")
        .or_else(|| thread_settings.get("sandboxPolicy"));
    if effective_sandbox.is_some_and(is_danger_full_access_policy) {
        ApprovalPolicy::Never
    } else {
        ApprovalPolicy::mcp_only()
    }
}

/// Prefix that every Droppen `request_id` for `run_id` carries.
pub(super) fn run_request_prefix(run_id: &str) -> String {
    format!("codex:{run_id}:")
}

/// Encode a Codex JSON-RPC server request id into a globally unique Droppen
/// `session_permissions.request_id` scoped to this app-server `run_id`.
pub(super) fn permission_request_id(run_id: &str, rpc_id: &Value) -> Option<String> {
    match rpc_id {
        Value::Number(num) => Some(format!("codex:{run_id}:n:{num}")),
        Value::String(text) if !text.is_empty() => Some(format!("codex:{run_id}:s:{text}")),
        _ => None,
    }
}

/// Whether `_meta.persist` advertises `"session"` persistence.
///
/// Only `"session"` is ever recognized; `"always"` is deliberately ignored so
/// Droppen never offers or emits `persist="always"` (which would mutate
/// `~/.codex/config.toml`).
pub(super) fn meta_supports_session_persist(meta: &Map<String, Value>) -> bool {
    match meta.get("persist") {
        Some(Value::String(value)) => value == "session",
        Some(Value::Array(items)) => items.iter().any(|item| item.as_str() == Some("session")),
        _ => false,
    }
}

fn build_approval_options(meta: &Map<String, Value>) -> Vec<PermissionOption> {
    let mut options = vec![PermissionOption {
        id: CODEX_ALLOW.to_string(),
        name: "Allow".to_string(),
        kind: PermissionOptionKind::AllowOnce,
    }];
    if meta_supports_session_persist(meta) {
        options.push(PermissionOption {
            id: CODEX_ALLOW_SESSION.to_string(),
            name: "Allow for this session".to_string(),
            // Intentionally uses `AllowAlways` so UI styles it as the secondary
            // persistent choice and `answer_permission` blocks agents from
            // selecting session-scoped rules; the wire response only ever emits
            // `_meta.persist = "session"`, never `"always"`.
            kind: PermissionOptionKind::AllowAlways,
        });
    }
    options.push(PermissionOption {
        id: CODEX_DENY.to_string(),
        name: "Deny".to_string(),
        kind: PermissionOptionKind::RejectOnce,
    });
    options
}

struct ElicitationEnvelope<'a> {
    rpc_id: &'a Value,
    meta: &'a Map<String, Value>,
    server: &'a str,
    tool: &'a str,
}

fn validate_elicitation_envelope<'a>(
    session_id: &str,
    active_turn: &str,
    value: &'a Value,
) -> Option<ElicitationEnvelope<'a>> {
    if value.get("method").and_then(Value::as_str) != Some("mcpServer/elicitation/request") {
        return None;
    }
    let rpc_id = value.get("id")?;
    let params = value.get("params").and_then(Value::as_object)?;
    if params.get("threadId").and_then(Value::as_str) != Some(session_id) {
        return None;
    }
    if params.get("turnId").and_then(Value::as_str) != Some(active_turn) {
        return None;
    }
    if params.get("mode").and_then(Value::as_str) != Some("form") {
        return None;
    }
    // `requestedSchema.properties` must exist and be an empty JSON object.
    let props = params
        .get("requestedSchema")
        .and_then(Value::as_object)
        .and_then(|schema| schema.get("properties"))
        .and_then(Value::as_object)?;
    if !props.is_empty() {
        return None;
    }
    let meta = params.get("_meta").and_then(Value::as_object)?;
    if meta.get("codex_approval_kind").and_then(Value::as_str) != Some("mcp_tool_call") {
        return None;
    }
    let server = params
        .get("serverName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let tool = meta
        .get("tool_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    Some(ElicitationEnvelope {
        rpc_id,
        meta,
        server,
        tool,
    })
}

fn match_active_mcp_call<'a>(
    active_calls: &'a [ActiveMcpToolCall],
    bound_ids: &HashSet<&str>,
    turn_id: &str,
    server: &str,
    tool: &str,
    meta_params: Option<&Value>,
) -> Option<&'a ActiveMcpToolCall> {
    // Match strictly on `(turn_id, server, tool, arguments)` where an omitted
    // `_meta.tool_params` equals `Value::Null` (verified on Codex 0.177.4 when
    // a tool is invoked with no arguments). Never fall back to an arbitrary
    // candidate with different arguments, so a server racing Codex's real
    // approval with guessed parameters cannot claim the item's approval slot.
    let wanted = meta_params.unwrap_or(&Value::Null);
    active_calls.iter().find(|call| {
        !call.approval_seen
            && call.turn_id == turn_id
            && call.server == server
            && call.tool == tool
            && &call.arguments == wanted
            && !bound_ids.contains(call.item_id.as_str())
    })
}

/// Parse an incoming Codex server JSON-RPC request if and only if:
/// 1. It is a `mcpServer/elicitation/request` for this session and active turn,
///    with `mode == "form"`, an empty `requestedSchema.properties` object, and
///    `_meta.codex_approval_kind == "mcp_tool_call"`.
/// 2. It matches an unbound in-flight `mcpToolCall` item started in the same
///    turn for the same `(server, tool)` pair.
///
/// The card's server name, tool name, arguments preview, and summary reason are
/// built strictly from Codex's `item/started` (`ActiveMcpToolCall`), never from
/// server-controlled `_meta` fields or `message`.
pub(super) fn parse_mcp_approval_request(
    run_id: &str,
    session_id: &str,
    active_turn: Option<&str>,
    active_calls: &[ActiveMcpToolCall],
    pending: &[PendingApproval],
    value: &Value,
    redact: impl Fn(&str) -> String,
) -> Option<PendingApproval> {
    let active_turn = active_turn?;
    let envelope = validate_elicitation_envelope(session_id, active_turn, value)?;
    let request_id = permission_request_id(run_id, envelope.rpc_id)?;
    let bound_ids: HashSet<&str> = pending.iter().filter_map(|p| p.tool_call_id.as_deref()).collect();
    let matched = match_active_mcp_call(
        active_calls,
        &bound_ids,
        active_turn,
        envelope.server,
        envelope.tool,
        envelope.meta.get("tool_params"),
    )?;

    let tool_label = format!("{}/{}", matched.server, matched.tool);
    let title_raw = format!("{}: {}", matched.server, matched.tool);
    let reason_raw = format!("Allow {} to run {}", matched.server, matched.tool);

    Some(PendingApproval {
        request_id,
        rpc_id: envelope.rpc_id.clone(),
        tool_call_id: Some(matched.item_id.clone()),
        turn_id: Some(matched.turn_id.clone()),
        tool_name: Some(permissions::clip_label(&tool_label, &redact)),
        title: permissions::clip_label(&title_raw, &redact),
        reason: Some(permissions::clip_label(&reason_raw, &redact)),
        input: permissions::format_input_preview(&matched.arguments, &redact),
        options: build_approval_options(envelope.meta),
    })
}

/// Empty JSON object (`{}`) sent as `content` on an accepted empty-schema
/// `mcpServer/elicitation/request` approval.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub(super) struct EmptyContent {}

/// Persistence scope emitted in `_meta.persist` on an accepted MCP approval.
///
/// Only `Session` exists so `"always"` (which would mutate
/// `~/.codex/config.toml`) is unrepresentable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum ElicitationPersist {
    Session,
}

/// `_meta` object attached when accepting an MCP approval for the current
/// session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub(super) struct ElicitationMeta {
    pub(super) persist: ElicitationPersist,
}

/// Wire `result` object for a Codex `McpServerElicitationRequestResponse`.
///
/// Illegal combinations (`decline` carrying `content`, or
/// `_meta.persist = "always"`) are unrepresentable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "action", rename_all = "lowercase")]
pub(super) enum ElicitationResult {
    Accept {
        content: EmptyContent,
        #[serde(rename = "_meta", skip_serializing_if = "Option::is_none")]
        meta: Option<ElicitationMeta>,
    },
    Decline,
}

impl ElicitationResult {
    pub(super) const fn accept() -> Self {
        Self::Accept {
            content: EmptyContent {},
            meta: None,
        }
    }

    pub(super) const fn accept_session() -> Self {
        Self::Accept {
            content: EmptyContent {},
            meta: Some(ElicitationMeta {
                persist: ElicitationPersist::Session,
            }),
        }
    }
}

/// Wire `result` object declining a Codex
/// `item/commandExecution/requestApproval` server request.
///
/// Only `Decline` exists because Droppen never approves command execution
/// requests through this path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "decision", rename_all = "lowercase")]
pub(super) enum CommandApprovalResult {
    Decline,
}

/// Build the Codex `McpServerElicitationRequestResponse` `result` object for a
/// user or parent-agent decision.
///
/// Only ever produces `accept`, `accept` + `_meta.persist = "session"`, or
/// `decline`; never emits `persist = "always"`.
pub(super) fn elicitation_result_for_reply(
    perm: &PendingApproval,
    reply: PermissionReply,
) -> Result<(PermissionState, Option<String>, ElicitationResult), String> {
    match reply {
        PermissionReply::Select(option_id) => {
            if !perm.options.iter().any(|opt| opt.id == option_id) {
                return Err(format!("unknown permission option: {option_id}"));
            }
            let result = match option_id.as_str() {
                CODEX_ALLOW => ElicitationResult::accept(),
                CODEX_ALLOW_SESSION => ElicitationResult::accept_session(),
                CODEX_DENY => ElicitationResult::Decline,
                other => return Err(format!("unknown permission option: {other}")),
            };
            Ok((PermissionState::Resolved, Some(option_id), result))
        }
        PermissionReply::DenyWithReason { option_id, .. } => match option_id {
            Some(option_id) => {
                let Some(option) = perm.options.iter().find(|opt| opt.id == option_id) else {
                    return Err(format!("unknown permission option: {option_id}"));
                };
                if matches!(option_id.as_str(), CODEX_ALLOW | CODEX_ALLOW_SESSION)
                    || matches!(option.kind, PermissionOptionKind::AllowOnce | PermissionOptionKind::AllowAlways)
                {
                    return Err(format!("cannot deny with allow option: {option_id}"));
                }
                Ok((PermissionState::Resolved, Some(option_id), ElicitationResult::Decline))
            }
            None => Ok((PermissionState::Cancelled, None, ElicitationResult::Decline)),
        },
        PermissionReply::Cancel => Ok((PermissionState::Cancelled, None, ElicitationResult::Decline)),
    }
}

impl CodexRuns {
    /// Sessions whose live Codex App Server can still receive a permission response.
    pub(super) fn codex_permission_holders(&self) -> Vec<String> {
        self.codex_servers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(_, handle)| handle.alive())
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Close every pending `session_permissions` row for `session_id` (used when
    /// a Codex App Server dies or is cold-respawned).
    pub(super) fn cancel_stored_permissions(&self, session_id: &str) {
        let store = self.host.permissions();
        let now = permissions::now_ms();
        for pending in store.pending_for(session_id) {
            store.close(&pending.request_id, PermissionState::Cancelled, now);
        }
    }

    /// Route a permission decision from the HTTP API or `droppen-agents` MCP
    /// tool to the live Codex App Server driver.
    pub(super) async fn codex_respond_permission(
        &self,
        id: &str,
        request_id: &str,
        reply: PermissionReply,
        by: Option<String>,
    ) -> PermissionOutcome {
        let Some(handle) = self.codex_handle(id) else {
            return PermissionOutcome::NoResident;
        };
        if !handle.alive() {
            return PermissionOutcome::NoResident;
        }
        let (respond, rx) = oneshot::channel();
        if handle
            .tx
            .send(Cmd::RespondPermission {
                request_id: request_id.to_owned(),
                reply,
                by,
                respond,
            })
            .is_err()
        {
            return PermissionOutcome::NoResident;
        }
        rx.await.unwrap_or(PermissionOutcome::Unreachable)
    }
}

impl Driver {
    /// Whether `request_id` belongs to the currently attached app-server run.
    fn belongs_to_current_run(&self, request_id: &str) -> bool {
        request_id.starts_with(&run_request_prefix(&self.record.run_id))
    }

    /// Effective permission mode to pass to `open_codex_thread` when respawning
    /// between turns for an extra-MCP refresh.
    pub(super) fn respawn_permission_hint(&self) -> Option<&'static str> {
        let next_sandbox = self
            .state
            .queue
            .first()
            .and_then(|msg| msg.params.get("sandboxPolicy"))
            .or_else(|| self.state.settings.get("sandboxPolicy"));
        if next_sandbox.is_some_and(is_danger_full_access_policy) {
            Some("full-access")
        } else {
            None
        }
    }

    /// Record an in-flight `mcpToolCall` item from Codex's `item/started`.
    pub(super) fn on_item_started(&mut self, params: &Value) {
        let Some(item) = params.get("item").and_then(Value::as_object) else {
            return;
        };
        if item.get("type").and_then(Value::as_str) != Some("mcpToolCall") {
            return;
        }
        let Some(item_id) = item.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            return;
        };
        let Some(turn_id) = params
            .get("turnId")
            .and_then(Value::as_str)
            .or(self.state.active.as_deref())
            .filter(|s| !s.is_empty())
        else {
            return;
        };
        let Some(server) = item.get("server").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
            return;
        };
        let Some(tool) = item.get("tool").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
            return;
        };
        let arguments = item.get("arguments").cloned().unwrap_or(Value::Null);
        if !self.state.active_mcp_calls.iter().any(|c| c.item_id == item_id) {
            self.state.active_mcp_calls.push(ActiveMcpToolCall {
                item_id: item_id.to_owned(),
                turn_id: turn_id.to_owned(),
                server: server.to_owned(),
                tool: tool.to_owned(),
                arguments,
                approval_seen: false,
            });
            self.checkpoint();
        }
    }

    /// Remove a finished `mcpToolCall` item on Codex's `item/completed`.
    pub(super) fn on_item_completed(&mut self, params: &Value) {
        let Some(item) = params.get("item").and_then(Value::as_object) else {
            return;
        };
        if item.get("type").and_then(Value::as_str) != Some("mcpToolCall") {
            return;
        }
        let Some(item_id) = item.get("id").and_then(Value::as_str) else {
            return;
        };
        let before = self.state.active_mcp_calls.len();
        self.state.active_mcp_calls.retain(|c| c.item_id != item_id);
        if self.state.active_mcp_calls.len() != before {
            self.checkpoint();
        }
    }

    /// Best-effort decline every pending approval on the outgoing process and
    /// cancel all stored rows before respawning a replacement Codex app-server
    /// (prevents stale cards from answering a new process whose RPC ids restart
    /// from 0).
    pub(super) async fn decline_and_clear_pending_permissions(&mut self) {
        let rpc_ids: Vec<Value> = self.state.pending_permissions.iter().map(|p| p.rpc_id.clone()).collect();
        for rpc_id in rpc_ids {
            let wire = Response {
                id: &rpc_id,
                result: ElicitationResult::Decline,
            };
            let _ = write(&mut self.link, &wire).await;
        }
        self.cancel_pending_permissions(None);
        self.runs.cancel_stored_permissions(&self.record.session_id);
        if !self.state.active_mcp_calls.is_empty() {
            self.state.active_mcp_calls.clear();
            self.checkpoint();
        }
    }

    /// If an older Codex CLI rejected a `turn/start` carrying `granular` or
    /// `approvalsReviewer`, downgrade to `never`, record a session notice, and
    /// retry once.
    pub(super) async fn maybe_downgrade_granular_turn(
        &mut self,
        index: usize,
        request: &str,
        error: &Value,
    ) -> Result<bool, InjectError> {
        if !request.starts_with("start:") || !self.state.granular_supported {
            return Ok(false);
        }
        let code = error.get("code").and_then(Value::as_i64);
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .or_else(|| error.as_str())
            .unwrap_or_default();
        let data = error.get("data");
        if !is_granular_approval_error(code, message, data) {
            return Ok(false);
        }
        tracing::warn!(
            session = %self.record.session_id,
            code,
            bytes = message.len(),
            "Codex rejected granular approvalPolicy on turn/start; falling back to approvalPolicy never"
        );
        self.state.granular_supported = false;
        self.checkpoint();
        self.runs
            .host
            .record_notice(Source::Codex, &self.record.session_id, GRANULAR_DOWNGRADE_NOTICE.to_string());
        self.submit(index, false).await?;
        Ok(true)
    }

    /// Handle an incoming Codex server JSON-RPC request (with both `method` and
    /// `id`).
    ///
    /// - `item/commandExecution/requestApproval` is explicitly declined with
    ///   `{"decision": "decline"}` (no card, no execution) so Codex tells the
    ///   model `"rejected by user"` instead of `"approval request failed"`.
    /// - Only MCP tool-call approvals matching an unseen in-flight `mcpToolCall`
    ///   item in the active turn are bridged into Droppen's permission prompt
    ///   queue (at most once per item).
    /// - Every other request is rejected with `-32601`.
    pub(super) async fn handle_server_request(&mut self, value: &Value) -> Result<(), InjectError> {
        if value.get("method").and_then(Value::as_str) == Some("item/commandExecution/requestApproval") {
            if let Some(rpc_id) = value.get("id") {
                let wire = Response {
                    id: rpc_id,
                    result: CommandApprovalResult::Decline,
                };
                return write(&mut self.link, &wire).await;
            }
            return Ok(());
        }
        let Some(pending) = parse_mcp_approval_request(
            &self.record.run_id,
            &self.record.session_id,
            self.state.active.as_deref(),
            &self.state.active_mcp_calls,
            &self.state.pending_permissions,
            value,
            |text| self.runs.host.redact(text),
        ) else {
            return reject_request(&mut self.link, value).await;
        };

        if let Some(item_id) = pending.tool_call_id.as_deref() {
            if let Some(call) = self.state.active_mcp_calls.iter_mut().find(|c| c.item_id == item_id) {
                call.approval_seen = true;
            }
        }

        let store = self.runs.host.permissions();
        let fresh = store.open(&pending.spec(&self.record.session_id), permissions::now_ms());
        if fresh && self.live() {
            if let Some(alerts) = self.runs.host.alerts.get() {
                alerts.question(
                    self.runs.host.paths.clone(),
                    Source::Codex,
                    self.record.session_id.clone(),
                    permissions::headline(&pending.title),
                );
            }
        }
        if !self.state.pending_permissions.iter().any(|p| p.request_id == pending.request_id) {
            self.state.pending_permissions.push(pending);
        }
        self.checkpoint();
        self.runs.host.announce(Source::Codex, &self.record.session_id);
        Ok(())
    }

    /// Handle Codex's `serverRequest/resolved` notification by clearing the
    /// matching pending permission if it is still open.
    pub(super) fn on_server_request_resolved(&mut self, params: &Value) {
        let Some(rpc_id) = params.get("requestId") else {
            return;
        };
        let Some(at) = self.state.pending_permissions.iter().position(|p| &p.rpc_id == rpc_id) else {
            return;
        };
        let removed = self.state.pending_permissions.remove(at);
        self.runs
            .host
            .permissions()
            .close(&removed.request_id, PermissionState::Cancelled, permissions::now_ms());
        self.checkpoint();
        self.runs.host.announce(Source::Codex, &self.record.session_id);
    }

    /// Cancel pending permissions and clear active MCP call tracking belonging
    /// to a completed/interrupted turn (or all when `turn_id` is `None`).
    pub(super) fn cancel_pending_permissions(&mut self, turn_id: Option<&str>) {
        let before_calls = self.state.active_mcp_calls.len();
        match turn_id {
            Some(tid) => self.state.active_mcp_calls.retain(|c| c.turn_id != tid),
            None => self.state.active_mcp_calls.clear(),
        }
        let mut changed = self.state.active_mcp_calls.len() != before_calls;
        if !self.state.pending_permissions.is_empty() {
            let now = permissions::now_ms();
            let store = self.runs.host.permissions();
            let mut kept = Vec::with_capacity(self.state.pending_permissions.len());
            for perm in std::mem::take(&mut self.state.pending_permissions) {
                let matches_turn = match turn_id {
                    Some(tid) => perm.turn_id.is_none() || perm.turn_id.as_deref() == Some(tid),
                    None => true,
                };
                if matches_turn {
                    store.close(&perm.request_id, PermissionState::Cancelled, now);
                    changed = true;
                } else {
                    kept.push(perm);
                }
            }
            self.state.pending_permissions = kept;
        }
        if changed {
            self.checkpoint();
            self.runs.host.announce(Source::Codex, &self.record.session_id);
        }
    }

    /// Cancel all pending permissions when the app-server connection drops.
    pub(super) fn on_disconnect_permissions(&mut self) {
        self.cancel_pending_permissions(None);
    }

    /// Once an adopted driver finishes replaying shim history, reconcile
    /// `state.pending_permissions` against SQLite `session_permissions`:
    /// - any entry whose `request_id` does not match the current `run_id` is
    ///   dropped and cancelled without writing to `self.link`;
    /// - still-pending rows stay open (and missing rows are re-opened without a
    ///   duplicate push alert) so the user can approve/deny after restart;
    /// - rows already settled in SQLite right before a crash have their stored
    ///   JSON-RPC response (or `decline`) written now so Codex never hangs;
    /// - stale pending DB rows not held by this driver are cancelled.
    pub(super) async fn maybe_reconcile_permissions(&mut self) {
        if !self.approvals.needs_reconcile || self.link.at() < self.link.total() {
            return;
        }
        self.approvals.needs_reconcile = false;

        let store = self.runs.host.permissions().clone();
        let now = permissions::now_ms();
        let prefix = run_request_prefix(&self.record.run_id);
        let held_ids: HashSet<String> = self
            .state
            .pending_permissions
            .iter()
            .filter(|p| p.request_id.starts_with(&prefix))
            .map(|p| p.request_id.clone())
            .collect();
        for stale in store.pending_for(&self.record.session_id) {
            if !held_ids.contains(&stale.request_id) {
                store.close(&stale.request_id, PermissionState::Cancelled, now);
            }
        }

        let mut still_pending = Vec::with_capacity(self.state.pending_permissions.len());
        let mut changed = false;
        for perm in std::mem::take(&mut self.state.pending_permissions) {
            if !perm.request_id.starts_with(&prefix) {
                store.close(&perm.request_id, PermissionState::Cancelled, now);
                changed = true;
                continue;
            }
            match store.get(&perm.request_id) {
                None => {
                    store.open(&perm.spec(&self.record.session_id), now);
                    still_pending.push(perm);
                }
                Some(stored) if stored.state == PermissionState::Pending => {
                    still_pending.push(perm);
                }
                Some(stored) => {
                    let write_result = match stored.delivery.filter(|v| v.get("id").is_some() && v.get("result").is_some()) {
                        Some(wire) => write(&mut self.link, &wire).await,
                        None => {
                            let fallback = Response {
                                id: &perm.rpc_id,
                                result: ElicitationResult::Decline,
                            };
                            write(&mut self.link, &fallback).await
                        }
                    };
                    if let Err(error) = write_result {
                        tracing::warn!(
                            session = %self.record.session_id,
                            request = %perm.request_id,
                            %error,
                            "cannot write settled Codex permission response after restart"
                        );
                        still_pending.push(perm);
                    } else {
                        changed = true;
                    }
                }
            }
        }
        self.state.pending_permissions = still_pending;
        if changed {
            self.checkpoint();
        }
        self.runs.host.announce(Source::Codex, &self.record.session_id);
    }

    /// Answer a pending Codex MCP approval request from the HTTP API or
    /// `droppen-agents` MCP tool.
    pub(super) async fn handle_respond_permission(
        &mut self,
        request_id: &str,
        reply: PermissionReply,
        by: Option<String>,
        respond: oneshot::Sender<PermissionOutcome>,
    ) {
        let outcome = self.respond_permission(request_id, reply, by).await;
        let _ = respond.send(outcome);
    }

    async fn respond_permission(
        &mut self,
        request_id: &str,
        reply: PermissionReply,
        by: Option<String>,
    ) -> PermissionOutcome {
        if self.approvals.needs_reconcile || self.link.at() < self.link.total() {
            return PermissionOutcome::NotReady;
        }
        if !self.belongs_to_current_run(request_id) {
            return PermissionOutcome::Unknown;
        }
        let Some(at) = self.state.pending_permissions.iter().position(|p| p.request_id == request_id) else {
            return PermissionOutcome::Unknown;
        };
        let perm = self.state.pending_permissions[at].clone();
        let (to, selected, result) = match elicitation_result_for_reply(&perm, reply) {
            Ok(parts) => parts,
            Err(why) => return PermissionOutcome::Invalid(why),
        };
        let wire_response = Response { id: &perm.rpc_id, result };
        // `permissions::Resolution::delivery` stores heterogeneous provider responses as `Value`.
        let delivery = serde_json::to_value(&wire_response).expect("typed Codex approval response serializes to JSON");
        let store = self.runs.host.permissions().clone();
        let now = permissions::now_ms();
        let resolution = permissions::Resolution {
            delivery: Some(&delivery),
            by: by.as_deref(),
            now,
        };
        let stored = match store.resolve(request_id, to, selected.as_deref(), resolution) {
            Ok(stored) => stored,
            Err(Some(current)) => {
                self.state.pending_permissions.remove(at);
                self.checkpoint();
                self.runs.host.announce(Source::Codex, &self.record.session_id);
                return PermissionOutcome::Resolved(current.wire());
            }
            Err(None) => {
                store.open(&perm.spec(&self.record.session_id), now);
                match store.resolve(request_id, to, selected.as_deref(), resolution) {
                    Ok(stored) => stored,
                    Err(Some(current)) => {
                        self.state.pending_permissions.remove(at);
                        self.checkpoint();
                        self.runs.host.announce(Source::Codex, &self.record.session_id);
                        return PermissionOutcome::Resolved(current.wire());
                    }
                    Err(None) => return PermissionOutcome::Unknown,
                }
            }
        };

        if let Err(error) = write(&mut self.link, &wire_response).await {
            tracing::warn!(
                session = %self.record.session_id,
                request = %request_id,
                %error,
                "cannot write permission response to Codex App Server"
            );
            store.rewind(request_id, to, now);
            return PermissionOutcome::Unreachable;
        }

        self.state.pending_permissions.remove(at);
        self.checkpoint();
        self.runs.host.announce(Source::Codex, &self.record.session_id);
        PermissionOutcome::Delivered(stored.wire())
    }
}
