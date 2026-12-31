//! Turn submission framing, respawn settings preservation, and
//! disconnected-process watch loop for [`super::driver::Driver`].

use std::time::Duration;

use droppen_base::procs;
use droppen_provider::common::QueueOutcome;
use droppen_provider::models::is_dangerous_permission;
use droppen_provider::{InjectError, LivePermission, LivePermissionPolicy, PermissionOutcome};
use droppen_sessions::Source;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::approval::resolve_turn_approval_policy;
use super::driver::Driver;
use super::protocol::{
    codex_permission_flags, permission_mode, write, Request, SandboxPolicy, StoredParams, ThreadSettings, TurnStartOnThread, TurnSteerParams,
};
use super::{Cmd, Message, State};

/// Thread settings captured from a live or crashed Codex session before a
/// respawn or recovery restart, so the replacement app-server's first
/// `turn/start` backfills omitted fields instead of falling back to Codex CLI
/// defaults returned by `thread/resume`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PreservedSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) sandbox_policy: Option<Value>,
}

fn non_empty_str(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
}

fn non_empty_sandbox_policy(value: Option<&Value>) -> Option<Value> {
    match value {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(Value::Object(map)) if map.is_empty() => None,
        Some(Value::Object(map))
            if map
                .get("type")
                .is_some_and(|kind| kind.is_null() || kind.as_str().is_some_and(|s| s.trim().is_empty())) =>
        {
            None
        }
        Some(other) => Some(other.clone()),
    }
}

impl PreservedSettings {
    pub(super) fn from_state(state: &State) -> Option<Self> {
        let existing = state.preserved_settings.as_ref();
        let model = non_empty_str(state.settings.get("model")).or_else(|| existing.and_then(|p| p.model.clone()));
        let effort = non_empty_str(state.settings.get("effort")).or_else(|| existing.and_then(|p| p.effort.clone()));
        let sandbox_policy = non_empty_sandbox_policy(state.settings.get("sandboxPolicy"))
            .or_else(|| existing.and_then(|p| p.sandbox_policy.clone()));
        if model.is_none() && effort.is_none() && sandbox_policy.is_none() {
            None
        } else {
            Some(Self {
                model,
                effort,
                sandbox_policy,
            })
        }
    }
}

/// Merge a newly opened or resumed Codex thread's settings with any settings
/// already established on `state`, ensuring `thread/resume` defaults never
/// clobber the session's active `model`, `effort`, or `sandboxPolicy`.
pub(super) fn apply_reopened_settings(state: &mut State, result: &Value) {
    let preserved = PreservedSettings::from_state(state);
    let default_model = &result["model"];
    let default_effort = &result["reasoningEffort"];
    let default_sandbox = &result["sandbox"];

    let model = preserved
        .as_ref()
        .and_then(|p| p.model.as_deref())
        .map(|m| Value::String(m.to_owned()))
        .unwrap_or_else(|| default_model.clone());
    let model_overrides_default = preserved
        .as_ref()
        .and_then(|p| p.model.as_deref())
        .is_some_and(|m| default_model.as_str() != Some(m));
    let effort = preserved
        .as_ref()
        .and_then(|p| p.effort.as_deref())
        .map(|e| Value::String(e.to_owned()))
        .unwrap_or_else(|| {
            if model_overrides_default {
                Value::Null
            } else {
                default_effort.clone()
            }
        });
    let sandbox_policy = preserved
        .as_ref()
        .and_then(|p| p.sandbox_policy.clone())
        .unwrap_or_else(|| default_sandbox.clone());

    state.settings = serde_json::to_value(ThreadSettings {
        model: &model,
        effort: &effort,
        sandbox_policy: &sandbox_policy,
    })
    .expect("thread settings encode");
    state.preserved_settings = preserved;
}

fn is_model_changed(wanted: Option<&str>, previous: Option<&str>) -> bool {
    match (wanted, previous) {
        (Some(wanted), Some(previous)) => wanted != previous,
        (Some(_), None) => true,
        (None, _) => false,
    }
}

/// Build the effective `turn/start` parameter map, stripping empty strings and
/// `null`s and backfilling any omitted fields from `preserved` (`sandboxPolicy`
/// only for non-chat sessions, and `effort` only when the message did not
/// switch to a different model).
pub(super) fn effective_turn_params(
    params: &Value,
    preserved: Option<&PreservedSettings>,
    is_chat: bool,
) -> Value {
    let mut out = params.clone();
    let Some(map) = out.as_object_mut() else {
        return out;
    };

    if non_empty_str(map.get("model")).is_none() {
        map.remove("model");
    }
    if non_empty_str(map.get("effort")).is_none() {
        map.remove("effort");
    }
    if non_empty_sandbox_policy(map.get("sandboxPolicy")).is_none() {
        map.remove("sandboxPolicy");
    }

    if let Some(preserved) = preserved {
        let explicit_model = non_empty_str(map.get("model"));
        let model_changed = is_model_changed(explicit_model.as_deref(), preserved.model.as_deref());
        if explicit_model.is_none() {
            if let Some(model) = preserved.model.as_deref().filter(|s| !s.trim().is_empty()) {
                map.insert("model".into(), Value::String(model.to_owned()));
            }
        }
        if !model_changed && !map.contains_key("effort") {
            if let Some(effort) = preserved.effort.as_deref().filter(|s| !s.trim().is_empty()) {
                map.insert("effort".into(), Value::String(effort.to_owned()));
            }
        }
        if !is_chat && !map.contains_key("sandboxPolicy") {
            if let Some(sandbox) = non_empty_sandbox_policy(preserved.sandbox_policy.as_ref()) {
                map.insert("sandboxPolicy".into(), sandbox);
            }
        }
    }

    out
}

/// Update `state.settings` after Codex acknowledges a `turn/start` and clear
/// any one-shot `preserved_settings` now that the replacement process holds the
/// session's settings.
///
/// On a live Codex thread, switching `model` without naming `effort` retains
/// the thread's existing `reasoning_effort` (per Codex's
/// `CollaborationMode::with_updates`), so `state.settings["effort"]` stays
/// intact. Only on a post-respawn turn that switched models without `effort`
/// (where `effective_turn_params` withheld the pre-respawn effort from the new
/// process) is `state.settings["effort"]` cleared to `null`.
pub(super) fn apply_turn_ack_settings(state: &mut State, sent_params: &Value, is_chat: bool) {
    let post_respawn = state.preserved_settings.is_some();
    let effective = effective_turn_params(sent_params, state.preserved_settings.as_ref(), is_chat);
    let prev_model = non_empty_str(state.settings.get("model"));
    let new_model = non_empty_str(effective.get("model"));
    let model_changed = is_model_changed(new_model.as_deref(), prev_model.as_deref());
    if let Some(model) = new_model {
        state.settings["model"] = Value::String(model);
    }
    if let Some(effort) = non_empty_str(effective.get("effort")) {
        state.settings["effort"] = Value::String(effort);
    } else if post_respawn && model_changed && state.settings.get("effort").is_some() {
        state.settings["effort"] = Value::Null;
    }
    if let Some(sandbox) = non_empty_sandbox_policy(effective.get("sandboxPolicy")) {
        state.settings["sandboxPolicy"] = sandbox;
    }
    state.preserved_settings = None;
}

impl Driver {
    /// Keep [`State::permission`] naming the policy a turn just started
    /// under: the name it already has while that still names the policy —
    /// a pick may have chosen it after this message was sent — else the one
    /// the message asked for. A message that named none left the policy as
    /// it was, and the name with it.
    pub(super) fn name_running_policy(&mut self, asked: Option<String>) {
        let running = &self.state.settings["sandboxPolicy"];
        if self
            .state
            .permission
            .as_deref()
            .is_some_and(|kept| super::protocol::names_policy(running, kept))
        {
            return;
        }
        if asked.is_some() {
            self.state.permission = asked;
        }
    }

    /// [`Cmd::PermissionPicked`]: a pick that runs the policy the session's
    /// turns already run under — `bypass-all` over `full-access`, or back —
    /// changes nothing in the process, so it is what the process runs from
    /// now on. A pick of another policy waits for the turn that carries it.
    pub(super) fn on_permission_picked(&mut self, permission: String) {
        if self.state.permission.as_deref() == Some(permission.as_str())
            || !super::protocol::names_policy(&self.state.settings["sandboxPolicy"], &permission)
        {
            return;
        }
        self.state.permission = Some(permission);
        self.checkpoint();
    }

    /// Running permission mode, treating unnamed `dangerFullAccess` as dangerous.
    pub(super) fn live_permission_mode(&self) -> Option<String> {
        permission_mode(&self.state.settings["sandboxPolicy"], self.state.permission.as_deref()).or_else(|| {
            matches!(SandboxPolicy::of_value(&self.state.settings["sandboxPolicy"]), Some(SandboxPolicy::DangerFullAccess))
                .then(|| "full-access".to_owned())
        })
    }

    /// Resolve effective permission for `message` against live state and stored pick.
    pub(super) fn resolve_live_permission(&self, message: &Message) -> LivePermission {
        let policy = if self.record.payload.chat == Some(true) {
            LivePermissionPolicy::Ignore
        } else {
            LivePermissionPolicy::ApplyNonWidening
        };
        let live_mode = self.live_permission_mode();
        self.runs.host.live_permission(Source::Codex, &self.record.session_id, message.permission.as_deref(), live_mode.as_deref(), policy)
    }

    /// Whether steering `message` into the active turn conflicts with its effective permission.
    pub(super) fn steer_permission_mismatch(&self, message: &Message) -> bool {
        let running = SandboxPolicy::of_value(&self.state.settings["sandboxPolicy"]);
        match self.resolve_live_permission(message) {
            LivePermission::Explicit(mode) | LivePermission::Stored(mode) => match SandboxPolicy::of_permission(&mode) {
                Some(wanted) => running != Some(wanted),
                None => self.live_permission_mode().as_deref().is_some_and(is_dangerous_permission),
            },
            LivePermission::KeepLive => message.params.get("sandboxPolicy").is_some_and(|wanted| {
                SandboxPolicy::of_value(wanted)
                    .map(|policy| running != Some(policy))
                    .unwrap_or_else(|| self.state.settings["sandboxPolicy"]["type"] != wanted["type"])
            }),
        }
    }

    /// Resolve a stored permission override for `turn/start` without mutating the queued message.
    pub(super) fn prepare_turn_permission(&self, index: usize) -> Result<Option<(String, Value)>, String> {
        let LivePermission::Stored(stored) = self.resolve_live_permission(&self.state.queue[index]) else {
            return Ok(None);
        };
        if codex_permission_flags(&stored).is_ok() {
            if let Some(policy) = SandboxPolicy::of_permission(&stored) {
                let sandbox = serde_json::to_value(policy).map_err(|error| format!("cannot encode Codex sandbox policy: {error}"))?;
                return Ok(Some((stored, sandbox)));
            }
        }
        self.runs.host.reject_or_clear_stale_live_permission(
            Source::Codex,
            &self.record.session_id,
            "Codex",
            &stored,
            self.live_permission_mode().as_deref(),
        )?;
        Ok(None)
    }

    /// Write a `turn/start` or `turn/steer` request to Codex, resolving
    /// `approvalPolicy` and `approvalsReviewer` against
    /// `self.state.granular_supported` and the turn's effective sandbox policy.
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
            let is_chat = self.record.payload.chat == Some(true);
            let mut effective_params =
                effective_turn_params(&message.params, self.state.preserved_settings.as_ref(), is_chat);
            if let Some(override_perm) = self.inflight_turn_permission.as_ref().filter(|ov| ov.request_id == id) {
                if let Some(map) = effective_params.as_object_mut() {
                    map.insert("sandboxPolicy".to_string(), override_perm.sandbox_policy.clone());
                }
            }
            let approval_policy =
                resolve_turn_approval_policy(self.state.granular_supported, &effective_params, &self.state.settings);
            let approvals_reviewer = self.state.granular_supported.then_some("user");
            let request = Request {
                id,
                method: "turn/start",
                params: TurnStartOnThread {
                    params: StoredParams(&effective_params),
                    approval_policy,
                    approvals_reviewer,
                    thread_id,
                    client_user_message_id: &message.id,
                },
            };
            write(&mut self.link, &request).await
        }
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
                Ok(Some(Cmd::RefreshMcp | Cmd::PermissionPicked(_))) => {}
                Ok(Some(Cmd::RespondPermission { respond, .. })) => {
                    let _ = respond.send(PermissionOutcome::Unreachable);
                }
                Ok(None) => break,
                Err(_) => {}
            }
        }
    }
}
