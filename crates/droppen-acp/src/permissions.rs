//! Shared ACP `session/request_permission` prompt queue for ACP-backed
//! providers (`droppen-provider-acp` and `droppen-provider-agy`).

use agent_client_protocol_schema::v1::{RequestPermissionOutcome, SelectedPermissionOutcome};
use droppen_provider::permissions::{self, PermissionSpec};
use droppen_provider::{PermissionOutcome, PermissionReply, RunHost};
use droppen_sessions::delivery::{PermissionOption, PermissionOptionKind, PermissionState};
use droppen_sessions::Source;
use tokio::sync::oneshot;

use crate::client::IncomingPermission;
use crate::protocol::ToolKind;

/// One live ACP tool permission prompt waiting for a user decision.
struct OpenPermission {
    request_id: String,
    options: Vec<PermissionOption>,
    reply: oneshot::Sender<RequestPermissionOutcome>,
}

/// FIFO queue of open ACP `session/request_permission` prompts for one session.
///
/// Coordinates SQLite persistence (`host.permissions()`), push notifications
/// (`host.alerts`), option validation, and JSON-RPC reply delivery so generic
/// ACP agents and Antigravity behave identically.
#[derive(Default)]
pub struct PermissionQueue {
    pending: Vec<OpenPermission>,
}

impl PermissionQueue {
    /// Whether no permission prompts are currently waiting on the user.
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    /// The oldest pending permission prompt's `request_id`, if any.
    pub fn front_id(&self) -> Option<String> {
        self.pending.first().map(|p| p.request_id.clone())
    }

    /// Record an incoming ACP permission prompt, persist it, and raise a push
    /// alert if it is fresh.
    ///
    /// Returns `true` when the prompt was queued (so the caller should update
    /// its mirror state and call `host.announce(...)`). Empty-option requests
    /// are immediately cancelled on the wire and return `false`.
    pub fn open(
        &mut self,
        host: &RunHost,
        source: Source,
        session_id: &str,
        incoming: IncomingPermission,
        redact: impl Fn(&str) -> String,
    ) -> bool {
        let request_id = droppen_provider::common::new_uuid();
        let tool = incoming.params.tool_call.as_ref();
        let tool_call_id = tool.map(|t| t.tool_call_id.clone()).filter(|id| !id.is_empty());
        let tool_name = tool.and_then(|t| t.kind).map(|kind| match kind {
            ToolKind::Execute => "shell",
            ToolKind::Read => "read",
            ToolKind::Edit => "edit",
            ToolKind::Delete => "delete",
            ToolKind::Move => "move",
            ToolKind::Search => "search",
            ToolKind::Fetch => "fetch",
            ToolKind::Think => "think",
            ToolKind::Other => "tool",
        });
        let raw_title = tool
            .and_then(|t| t.title.as_deref())
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .unwrap_or(tool_name.unwrap_or("Tool permission"));
        let title = permissions::clip_label(raw_title, &redact);
        let input = tool
            .and_then(|t| t.raw_input.as_ref())
            .and_then(|v| permissions::format_input_preview(v, &redact));
        let options: Vec<PermissionOption> = incoming
            .params
            .options
            .into_iter()
            .filter(|opt| !opt.option_id.trim().is_empty())
            .map(|opt| {
                let kind = PermissionOptionKind::from(opt.kind);
                let label = if opt.name.trim().is_empty() {
                    opt.option_id.clone()
                } else {
                    permissions::clip_label(&opt.name, &redact)
                };
                PermissionOption {
                    id: opt.option_id,
                    name: label,
                    kind,
                }
            })
            .collect();
        if options.is_empty() {
            let _ = incoming.reply.send(RequestPermissionOutcome::Cancelled);
            return false;
        }
        let spec = PermissionSpec {
            request_id: request_id.clone(),
            session_id: session_id.to_string(),
            tool_call_id,
            title: title.clone(),
            tool_name: tool_name.map(str::to_owned),
            reason: None,
            input,
            options: options.clone(),
        };
        let fresh = host.permissions().open(&spec, permissions::now_ms());
        if fresh {
            if let Some(alerts) = host.alerts.get() {
                alerts.question(
                    host.paths.clone(),
                    source,
                    session_id.to_string(),
                    permissions::headline(&title),
                );
            }
        }
        self.pending.push(OpenPermission {
            request_id,
            options,
            reply: incoming.reply,
        });
        true
    }

    /// Resolve a pending permission prompt by `request_id`.
    ///
    /// Returns `(outcome, changed)` where `changed` is `true` whenever a queued
    /// prompt was removed and the caller should sync mirror state and announce.
    pub fn resolve(
        &mut self,
        host: &RunHost,
        request_id: &str,
        reply: PermissionReply,
        by: Option<String>,
    ) -> (PermissionOutcome, bool) {
        let Some(at) = self.pending.iter().position(|p| p.request_id == request_id) else {
            return (PermissionOutcome::Unknown, false);
        };
        let (to, selected, wire_outcome) = match reply {
            PermissionReply::Select(option_id) => {
                if !self.pending[at].options.iter().any(|opt| opt.id == option_id) {
                    return (PermissionOutcome::Invalid(format!("unknown permission option: {option_id}")), false);
                }
                (
                    PermissionState::Resolved,
                    Some(option_id.clone()),
                    RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(option_id)),
                )
            }
            PermissionReply::DenyWithReason { option_id: Some(option_id), .. } => {
                let Some(option) = self.pending[at].options.iter().find(|opt| opt.id == option_id) else {
                    return (PermissionOutcome::Invalid(format!("unknown permission option: {option_id}")), false);
                };
                if matches!(option.kind, PermissionOptionKind::AllowOnce | PermissionOptionKind::AllowAlways) {
                    return (PermissionOutcome::Invalid(format!("cannot deny with allow option: {option_id}")), false);
                }
                (
                    PermissionState::Resolved,
                    Some(option_id.clone()),
                    RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(option_id)),
                )
            }
            PermissionReply::DenyWithReason { option_id: None, .. } | PermissionReply::Cancel => {
                (PermissionState::Cancelled, None, RequestPermissionOutcome::Cancelled)
            }
        };
        let now = permissions::now_ms();
        match host.permissions().resolve(
            request_id,
            to,
            selected.as_deref(),
            permissions::Resolution {
                delivery: None,
                by: by.as_deref(),
                now,
            },
        ) {
            Ok(stored) => {
                let open = self.pending.remove(at);
                let _ = open.reply.send(wire_outcome);
                (PermissionOutcome::Delivered(stored.wire()), true)
            }
            Err(Some(current)) => {
                let open = self.pending.remove(at);
                let _ = open.reply.send(RequestPermissionOutcome::Cancelled);
                (PermissionOutcome::Resolved(current.wire()), true)
            }
            Err(None) => (PermissionOutcome::Unknown, false),
        }
    }

    /// Cancel and close every open permission prompt. Returns `true` if at
    /// least one prompt was cancelled.
    pub fn cancel_all(&mut self, host: &RunHost) -> bool {
        if self.pending.is_empty() {
            return false;
        }
        let store = host.permissions();
        let now = permissions::now_ms();
        for open in self.pending.drain(..) {
            store.close(&open.request_id, PermissionState::Cancelled, now);
            let _ = open.reply.send(RequestPermissionOutcome::Cancelled);
        }
        true
    }

    /// Open a permission prompt, syncing mirror state and announcing to the
    /// feed when queued.
    pub fn open_and_announce(
        &mut self,
        host: &RunHost,
        source: Source,
        session_id: &str,
        incoming: IncomingPermission,
        redact: impl Fn(&str) -> String,
        sync: impl FnOnce(Option<String>),
    ) {
        if self.open(host, source, session_id, incoming, redact) {
            sync(self.front_id());
            host.announce(source, session_id);
        }
    }

    /// Resolve a permission prompt, syncing mirror state and announcing when
    /// the queue changed.
    pub fn resolve_and_announce(
        &mut self,
        host: &RunHost,
        source: Source,
        session_id: &str,
        request_id: &str,
        reply: PermissionReply,
        by: Option<String>,
        sync: impl FnOnce(Option<String>),
    ) -> PermissionOutcome {
        let (outcome, changed) = self.resolve(host, request_id, reply, by);
        if changed {
            sync(self.front_id());
            host.announce(source, session_id);
        }
        outcome
    }

    /// Cancel every open permission prompt, syncing mirror state and announcing
    /// when any prompt was cancelled.
    pub fn cancel_all_and_announce(
        &mut self,
        host: &RunHost,
        source: Source,
        session_id: &str,
        sync: impl FnOnce(Option<String>),
    ) {
        if self.cancel_all(host) {
            sync(self.front_id());
            host.announce(source, session_id);
        }
    }
}
