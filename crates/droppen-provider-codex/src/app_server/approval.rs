//! Granular MCP approval policy negotiation, `mcpServer/elicitation/request`
//! filtering, Droppen permission-prompt bridging, and restart reconciliation
//! for Codex App Server sessions.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio::sync::oneshot;

use droppen_base::procs;
use droppen_provider::common::QueueOutcome;
use droppen_provider::permissions::{self, PermissionSpec};
use droppen_provider::{shim, InjectError, PermissionOutcome, PermissionReply};
use droppen_sessions::delivery::{PermissionOption, PermissionOptionKind, PermissionState};
use droppen_sessions::Source;
use std::time::Duration;

use super::driver::Driver;
use super::mcp::{CodexMcpSetup, CodexOpenArgs};
use super::protocol::{
    is_granular_approval_error, reject_request, rpc_raw, write, ApprovalPolicy, ClientInfo, InitializeCapabilities,
    InitializeParams, NoParams, Notification, Request, RpcFailure, StoredParams, ThreadParams, TurnStartOnThread,
    TurnSteerParams,
};
use super::{Cmd, CodexRuns, CHAT_SYSTEM_PROMPT};

/// Option id for approving a single Codex MCP tool call (`action: "accept"`).
pub(crate) const CODEX_ALLOW: &str = "allow";
/// Option id for approving a Codex MCP tool call for the current session
/// (`action: "accept"`, `_meta.persist: "session"`).
pub(crate) const CODEX_ALLOW_SESSION: &str = "allow_session";
/// Option id for declining a Codex MCP tool call (`action: "decline"`).
pub(crate) const CODEX_DENY: &str = "deny";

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
    /// Optional Codex turn id correlated with this elicitation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) turn_id: Option<String>,
    /// MCP server name reported by Codex.
    pub(super) server_name: String,
    /// Formatted `<server>/<tool>` label for badges, `list_pending`, and audit messages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) tool_name: Option<String>,
    /// Short human-readable title shown in the permission card.
    pub(super) title: String,
    /// Optional prompt message or tool description shown under the title.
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
            tool_call_id: None,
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

fn format_tool_params_display(value: &Value, redact: &impl Fn(&str) -> String) -> Option<String> {
    if let Some(items) = value.as_array() {
        let mut lines = Vec::new();
        for item in items {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let key = obj
                .get("display_name")
                .or_else(|| obj.get("name"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let Some(val) = obj.get("value") else {
                continue;
            };
            let rendered = match val {
                Value::String(text) => text.clone(),
                other => serde_json::to_string(other).unwrap_or_default(),
            };
            match key {
                Some(name) => lines.push(format!("{name}: {rendered}")),
                None if !rendered.trim().is_empty() => lines.push(rendered),
                None => {}
            }
        }
        if !lines.is_empty() {
            return permissions::format_input_preview(&Value::String(lines.join("\n")), redact);
        }
    }
    permissions::format_input_preview(value, redact)
}

/// Parse an incoming Codex server JSON-RPC request if and only if it is an MCP
/// tool-call approval (`method == "mcpServer/elicitation/request"`,
/// `mode == "form"`, matching `threadId`, empty form schema properties, and
/// `_meta.codex_approval_kind == "mcp_tool_call"`).
///
/// Every other elicitation (generic forms, URLs, verification challenges) and
/// every other server request returns `None` so the caller rejects it with
/// `-32601`.
pub(super) fn parse_mcp_approval_request(
    run_id: &str,
    session_id: &str,
    value: &Value,
    redact: impl Fn(&str) -> String,
) -> Option<PendingApproval> {
    if value.get("method").and_then(Value::as_str) != Some("mcpServer/elicitation/request") {
        return None;
    }
    let rpc_id = value.get("id")?;
    let request_id = permission_request_id(run_id, rpc_id)?;
    let params = value.get("params").and_then(Value::as_object)?;
    if params.get("threadId").and_then(Value::as_str) != Some(session_id) {
        return None;
    }
    if params.get("mode").and_then(Value::as_str) != Some("form") {
        return None;
    }
    if let Some(props) = params
        .get("requestedSchema")
        .and_then(|schema| schema.get("properties"))
        .and_then(Value::as_object)
    {
        if !props.is_empty() {
            return None;
        }
    }
    let meta = params.get("_meta").and_then(Value::as_object)?;
    if meta.get("codex_approval_kind").and_then(Value::as_str) != Some("mcp_tool_call") {
        return None;
    }

    let server_raw = params
        .get("serverName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("mcp");
    let tool_raw = meta
        .get("tool_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let server_name = permissions::clip_label(server_raw, &redact);
    let (tool_label, title_raw) = match tool_raw {
        Some(tool) => (format!("{server_raw}/{tool}"), format!("{server_raw}: {tool}")),
        None => (server_raw.to_string(), server_raw.to_string()),
    };
    let tool_name = Some(permissions::clip_label(&tool_label, &redact));
    let title = permissions::clip_label(&title_raw, &redact);
    let reason = params
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| meta.get("tool_description").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|text| permissions::clip_label(text, &redact));
    let input = meta
        .get("tool_params")
        .and_then(|params_val| permissions::format_input_preview(params_val, &redact))
        .or_else(|| {
            meta.get("tool_params_display")
                .and_then(|display_val| format_tool_params_display(display_val, &redact))
        });

    let mut options = vec![PermissionOption {
        id: CODEX_ALLOW.to_string(),
        name: "Allow".to_string(),
        kind: PermissionOptionKind::AllowOnce,
    }];
    if meta_supports_session_persist(meta) {
        options.push(PermissionOption {
            id: CODEX_ALLOW_SESSION.to_string(),
            name: "Allow for this session".to_string(),
            kind: PermissionOptionKind::AllowAlways,
        });
    }
    options.push(PermissionOption {
        id: CODEX_DENY.to_string(),
        name: "Deny".to_string(),
        kind: PermissionOptionKind::RejectOnce,
    });

    Some(PendingApproval {
        request_id,
        rpc_id: rpc_id.clone(),
        turn_id: params.get("turnId").and_then(Value::as_str).map(str::to_owned),
        server_name,
        tool_name,
        title,
        reason,
        input,
        options,
    })
}

/// Build the Codex `McpServerElicitationRequestResponse` `result` object for a
/// user or parent-agent decision.
///
/// Only ever produces `accept`, `accept` + `_meta.persist = "session"`, or
/// `decline`; never emits `persist = "always"`.
pub(super) fn elicitation_result_for_reply(
    perm: &PendingApproval,
    reply: PermissionReply,
) -> Result<(PermissionState, Option<String>, Value), String> {
    match reply {
        PermissionReply::Select(option_id) => {
            if !perm.options.iter().any(|opt| opt.id == option_id) {
                return Err(format!("unknown permission option: {option_id}"));
            }
            let result = match option_id.as_str() {
                CODEX_ALLOW => json!({ "action": "accept", "content": {} }),
                CODEX_ALLOW_SESSION => json!({
                    "action": "accept",
                    "content": {},
                    "_meta": { "persist": "session" }
                }),
                CODEX_DENY => decline_result(),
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
                Ok((PermissionState::Resolved, Some(option_id), decline_result()))
            }
            None => Ok((PermissionState::Cancelled, None, decline_result())),
        },
        PermissionReply::Cancel => Ok((PermissionState::Cancelled, None, decline_result())),
    }
}

fn decline_result() -> Value {
    json!({ "action": "decline" })
}

fn jsonrpc_response(rpc_id: &Value, result: Value) -> Value {
    json!({ "id": rpc_id, "result": result })
}

/// Perform `initialize` + `initialized` + `thread/start|resume` with automatic
/// compatibility fallback when an older Codex CLI does not support
/// `experimentalApi`, `granular` approval policy, or `excludeTurns`.
pub(super) async fn handshake_initialize_and_open_thread(
    runs: &CodexRuns,
    link: &mut shim::Link,
    req: &CodexOpenArgs<'_>,
    mcp_setup: &CodexMcpSetup,
) -> Result<(Value, bool), (InjectError, bool)> {
    let launch = req.account.map(|account| &account.launch);
    let client_info = || ClientInfo {
        name: "remote_hand",
        title: "remote-hand",
        version: droppen_http::PACKAGE_VERSION,
    };

    let mut granular_supported = true;
    match rpc_raw(
        runs,
        link,
        "initialize",
        InitializeParams {
            client_info: client_info(),
            capabilities: Some(InitializeCapabilities { experimental_api: true }),
        },
    )
    .await
    {
        Ok(_) => {}
        Err(failure) if failure.is_initialize_capabilities_rejection() => {
            let (code, bytes) = failure.log_fields();
            tracing::warn!(
                code,
                bytes,
                "Codex rejected experimentalApi capability on initialize; falling back to approvalPolicy never"
            );
            granular_supported = false;
            rpc_raw(
                runs,
                link,
                "initialize",
                InitializeParams {
                    client_info: client_info(),
                    capabilities: None,
                },
            )
            .await
            .map_err(|f| (f.into_inject_error(), false))?;
        }
        Err(failure) => return Err((failure.into_inject_error(), false)),
    }

    write(
        link,
        &Notification {
            method: "initialized",
            params: NoParams {},
        },
    )
    .await
    .map_err(|e| (e, false))?;

    let mut params = ThreadParams {
        cwd: req.thread_cwd,
        approval_policy: approval_policy_for_permission(req.permission, req.chat, granular_supported),
        thread_id: req.id,
        exclude_turns: req.id.is_some(),
        model_provider: launch
            .is_some_and(|launch| !launch.extra_args.is_empty())
            .then_some(crate::login::CODEX_PROVIDER_ID),
        base_instructions: req.chat.then_some(CHAT_SYSTEM_PROMPT),
        config: mcp_setup.thread_config(),
    };

    let method = if req.id.is_some() { "thread/resume" } else { "thread/start" };
    loop {
        match rpc_raw(runs, link, method, &params).await {
            Ok(result) => return Ok((result, granular_supported)),
            Err(failure) if params.exclude_turns && failure.is_exclude_turns_rejection() => {
                let (code, bytes) = failure.log_fields();
                tracing::warn!(
                    session = req.id.unwrap_or_default(),
                    code,
                    bytes,
                    "Codex rejected excludeTurns on thread/resume; retrying once without excludeTurns"
                );
                params.exclude_turns = false;
            }
            Err(failure) if params.approval_policy.is_granular() && failure.is_granular_approval_rejection() => {
                let (code, bytes) = failure.log_fields();
                tracing::warn!(
                    session = req.id.unwrap_or_default(),
                    method,
                    code,
                    bytes,
                    "Codex rejected granular approvalPolicy; falling back to approvalPolicy never"
                );
                granular_supported = false;
                params.approval_policy = ApprovalPolicy::Never;
            }
            Err(failure) => return Err(split_failure(failure)),
        }
    }
}

fn split_failure(failure: RpcFailure) -> (InjectError, bool) {
    let is_mcp = failure.is_mcp_config_error();
    (failure.into_inject_error(), is_mcp)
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

    /// Write a `turn/start` or `turn/steer` request to Codex, resolving
    /// `approvalPolicy` against `self.state.granular_supported` and the turn's
    /// effective sandbox policy.
    pub(super) async fn write_turn_submission(
        &mut self,
        index: usize,
        steer: bool,
        id: &str,
    ) -> Result<(), InjectError> {
        let message = &self.state.queue[index];
        let thread_id = self.record.session_id.as_str();
        if steer {
            let request = Request {
                id,
                method: "turn/steer",
                params: TurnSteerParams {
                    thread_id,
                    expected_turn_id: self.state.active.as_deref(),
                    input: &message.params["input"],
                    client_user_message_id: &message.id,
                },
            };
            write(&mut self.link, &request).await
        } else {
            let approval_policy =
                resolve_turn_approval_policy(self.state.granular_supported, &message.params, &self.state.settings);
            let request = Request {
                id,
                method: "turn/start",
                params: TurnStartOnThread {
                    params: StoredParams(&message.params),
                    approval_policy,
                    thread_id,
                    client_user_message_id: &message.id,
                },
            };
            write(&mut self.link, &request).await
        }
    }

    /// If an older Codex CLI rejected a `turn/start` carrying `granular`
    /// (for instance when a session opened under `full-access` and later
    /// switched to `workspace-write`), downgrade to `never` and retry once.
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
        if !is_granular_approval_error(code, message) {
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
        self.submit(index, false).await?;
        Ok(true)
    }

    /// Handle an incoming Codex server JSON-RPC request (with both `method` and
    /// `id`). Only MCP tool-call approvals are bridged into Droppen's
    /// permission prompt queue; every other request is rejected with `-32601`.
    pub(super) async fn handle_server_request(&mut self, value: &Value) -> Result<(), InjectError> {
        let Some(pending) = parse_mcp_approval_request(
            &self.record.run_id,
            &self.record.session_id,
            value,
            |text| self.runs.host.redact(text),
        ) else {
            return reject_request(&mut self.link, value).await;
        };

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

    /// Cancel pending permissions belonging to a completed/interrupted turn (or
    /// all pending permissions when `turn_id` is `None`).
    pub(super) fn cancel_pending_permissions(&mut self, turn_id: Option<&str>) {
        if self.state.pending_permissions.is_empty() {
            return;
        }
        let now = permissions::now_ms();
        let store = self.runs.host.permissions();
        let mut kept = Vec::with_capacity(self.state.pending_permissions.len());
        let mut removed_any = false;
        for perm in std::mem::take(&mut self.state.pending_permissions) {
            let matches_turn = match turn_id {
                Some(tid) => perm.turn_id.is_none() || perm.turn_id.as_deref() == Some(tid),
                None => true,
            };
            if matches_turn {
                store.close(&perm.request_id, PermissionState::Cancelled, now);
                removed_any = true;
            } else {
                kept.push(perm);
            }
        }
        self.state.pending_permissions = kept;
        if removed_any {
            self.checkpoint();
            self.runs.host.announce(Source::Codex, &self.record.session_id);
        }
    }

    /// Cancel all pending permissions when the app-server connection drops.
    pub(super) fn on_disconnect_permissions(&mut self) {
        self.cancel_pending_permissions(None);
    }

    /// Keep the session claim while a disconnected Codex process is still alive
    /// so no replacement spawns beside an orphan, answering incoming commands
    /// honestly while waiting.
    pub(super) async fn wait_disconnected_process(&mut self) {
        while procs::is_same_process(self.record.cli_pid, self.record.pid_token.as_deref()) {
            match tokio::time::timeout(Duration::from_secs(2), self.rx.recv()).await {
                Ok(Some(Cmd::Interrupt(_))) => self.link.kill_claude(libc::SIGTERM),
                Ok(Some(Cmd::Deliver(_, _, reply))) => {
                    let _ = reply.send(Err(InjectError::message(
                        "Codex connection lost; restart the server to reattach",
                    )));
                }
                Ok(Some(Cmd::Archive(reply))) => {
                    let _ = reply.send(Err(InjectError::message(
                        "Codex connection lost; restart the server to reattach before archiving",
                    )));
                }
                Ok(Some(Cmd::Queue { reply, .. })) => {
                    let _ = reply.send(QueueOutcome::Unreachable);
                }
                Ok(Some(Cmd::Retire(reply))) => {
                    let _ = reply.send(Err(InjectError::message(
                        "Codex connection lost; restart the server to reattach",
                    )));
                }
                Ok(Some(Cmd::RefreshMcp)) => {}
                Ok(Some(Cmd::RespondPermission { respond, .. })) => {
                    let _ = respond.send(PermissionOutcome::Unreachable);
                }
                Ok(None) => break,
                Err(_) => {}
            }
        }
    }

    /// Once an adopted driver finishes replaying shim history, reconcile
    /// `state.pending_permissions` against SQLite `session_permissions`:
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
        let held_ids: HashSet<String> = self
            .state
            .pending_permissions
            .iter()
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
            match store.get(&perm.request_id) {
                None => {
                    store.open(&perm.spec(&self.record.session_id), now);
                    still_pending.push(perm);
                }
                Some(stored) if stored.state == PermissionState::Pending => {
                    still_pending.push(perm);
                }
                Some(stored) => {
                    let wire = stored
                        .delivery
                        .filter(|v| v.get("id").is_some() && v.get("result").is_some())
                        .unwrap_or_else(|| jsonrpc_response(&perm.rpc_id, decline_result()));
                    if let Err(error) = write(&mut self.link, &wire).await {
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
        let Some(at) = self.state.pending_permissions.iter().position(|p| p.request_id == request_id) else {
            return PermissionOutcome::Unknown;
        };
        let perm = self.state.pending_permissions[at].clone();
        let (to, selected, result_value) = match elicitation_result_for_reply(&perm, reply) {
            Ok(parts) => parts,
            Err(why) => return PermissionOutcome::Invalid(why),
        };
        let wire_response = jsonrpc_response(&perm.rpc_id, result_value);
        let store = self.runs.host.permissions().clone();
        let now = permissions::now_ms();
        let stored = match store.resolve(request_id, to, selected.as_deref(), Some(&wire_response), by.as_deref(), now) {
            Ok(stored) => stored,
            Err(Some(current)) => {
                self.state.pending_permissions.remove(at);
                self.checkpoint();
                self.runs.host.announce(Source::Codex, &self.record.session_id);
                return PermissionOutcome::Resolved(current.wire());
            }
            Err(None) => {
                store.open(&perm.spec(&self.record.session_id), now);
                match store.resolve(request_id, to, selected.as_deref(), Some(&wire_response), by.as_deref(), now) {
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
