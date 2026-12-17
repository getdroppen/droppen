//! One Antigravity (`agy`) session driver: manages the `agy acp` child
//! process, message queue, tool permissions, Turbo mode, transcript recording,
//! rate-limit detection, hold queue, and automatic / ahead-of-limit account
//! rotation.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

mod handle;
mod idle;
mod mcp;
mod rotation;

use droppen_accounts::rest::{self, Observation};
use droppen_accounts::rotation::{self, Near};
use droppen_accounts::store::AccountProvider;
use droppen_acp::client::IncomingPermission;
use droppen_acp::conn::Event;
use droppen_acp::launch::StartedAcp;
use droppen_acp::permissions::PermissionQueue;
use droppen_acp::protocol::{category, option_for, ConfigOption, SessionModes};
use droppen_acp::runtime::{build_prompt_blocks, Transcript};
use droppen_acp::transcript::{recent_handoff_context, Record, Translator};
use droppen_base::time::iso8601;
use droppen_http::openapi_ext::Nullable;
use droppen_provider::models::TURBO_PERMISSION;
use droppen_provider::rotation::{
    build_hold_decision, build_switch_decision, evaluate_hold, plan_after_limit, plan_ahead_switch,
    record_decision_and_alert, Choice, Hold, HoldCheck, LimitHit,
};
use droppen_provider::{
    InjectError, McpLease, PermissionOutcome, PermissionReply, Phase, Placement, QueueOutcome, ResidentState, RunHost, Sent,
};
use droppen_sessions::account::{AccountRef, RotationOutcome, RotationTrigger};
use droppen_sessions::{Injection, InjectionRunState, Source, TurboLive};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use crate::limits::classify_agy_error;
use crate::login::agy_model_family;

use idle::IdleState;
use mcp::{AgyRuntime, McpRenewal};

pub(super) const CONFIG_TIMEOUT: Duration = if cfg!(test) { Duration::from_secs(5) } else { Duration::from_secs(60) };
pub(super) const TURBO_FLAG: &str = "--dangerously-skip-permissions";
pub(super) const TURBO_MODE: &str = "auto";
const MAX_RESPAWNS_PER_TURN: usize = 4;

/// Initialization parameters for constructing a [`Driver`].
pub(crate) struct DriverInit {
    pub(crate) session_id: String,
    pub(crate) agent_session_id: String,
    pub(crate) workdir: PathBuf,
    pub(crate) transcript: Transcript,
    pub(crate) host: Arc<RunHost>,
    pub(crate) runs: std::sync::Weak<crate::AgyRuns>,
    pub(crate) state: Arc<Mutex<State>>,
    pub(crate) cmds: mpsc::UnboundedReceiver<Cmd>,
    pub(crate) started: StartedAcp,
    pub(crate) account_id: Option<String>,
    pub(crate) turbo: bool,
    pub(crate) mcp_lease: Option<Arc<dyn McpLease>>,
    pub(crate) mcp_refresh: Arc<AtomicBool>,
    pub(crate) on_exit: Box<dyn FnOnce() + Send + Sync>,
}

/// Live session driver owning one `agy acp` process and orchestrating turns,
/// permissions, Turbo, transcript writes, and account rotation.
pub(crate) struct Driver {
    session_id: String,
    agent_session_id: String,
    workdir: PathBuf,
    transcript: Transcript,
    host: Arc<RunHost>,
    runs: std::sync::Weak<crate::AgyRuns>,
    state: Arc<Mutex<State>>,
    cmds: mpsc::UnboundedReceiver<Cmd>,
    runtime: AgyRuntime,
    translator: Translator,
    account_id: Option<String>,
    turbo: bool,
    on_exit: Box<dyn FnOnce() + Send + Sync>,
    pending_permissions: PermissionQueue,
    in_flight: Option<Message>,
    rotation: RotationState,
    idle: IdleState,
    mcp: McpRenewal,
    fatal: Option<String>,
}

impl Driver {
    pub(crate) fn new(init: DriverInit) -> Self {
        Self {
            session_id: init.session_id,
            agent_session_id: init.agent_session_id,
            workdir: init.workdir,
            transcript: init.transcript,
            host: init.host,
            runs: init.runs,
            state: init.state,
            cmds: init.cmds,
            runtime: AgyRuntime::from_started(init.started),
            translator: Translator::default(),
            account_id: init.account_id,
            turbo: init.turbo,
            on_exit: init.on_exit,
            pending_permissions: PermissionQueue::default(),
            in_flight: None,
            rotation: RotationState::default(),
            idle: IdleState::new(),
            mcp: McpRenewal::new(init.mcp_lease, init.mcp_refresh),
            fatal: None,
        }
    }

    pub(crate) async fn run(mut self) {
        let mut policy_rx = droppen_provider::idle_exit::subscribe();
        let mut hold_tick = tokio::time::interval(Duration::from_secs(5));
        hold_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut shutdown_reply: Option<oneshot::Sender<bool>> = None;

        loop {
            if let Some(reason) = self.fatal.take() {
                self.fail_remaining_queue(&reason).await;
                break;
            }
            if !self.try_renew_mcp() {
                break;
            }
            let idle_deadline = self.next_idle_deadline();

            tokio::select! {
                cmd = self.cmds.recv() => {
                    match cmd {
                        Some(Cmd::Shutdown { only_if_idle, reply }) => {
                            if only_if_idle && !self.is_idle_for_retirement() {
                                let _ = reply.send(false);
                            } else {
                                shutdown_reply = Some(reply);
                                break;
                            }
                        }
                        Some(other) => self.handle_cmd(other).await,
                        None => break,
                    }
                }
                perm = self.runtime.perms_rx.recv() => {
                    if let Some(incoming) = perm {
                        self.handle_incoming_permission(incoming).await;
                    }
                }
                event = self.runtime.conn.events.recv() => {
                    match event {
                        Some(Event::Update(note)) => {
                            let records = self.translator.update(&note.update);
                            self.append_records(&records).await;
                            self.apply_config_update(&note.update);
                        }
                        Some(Event::Prompted(result)) => {
                            self.handle_turn_end(result).await;
                        }
                        Some(Event::Closed) | None => {
                            if self.in_flight.is_some() {
                                let err = self.runtime.stderr.text();
                                let msg = if err.is_empty() {
                                    "Antigravity exited during the turn".to_string()
                                } else {
                                    self.host.redact(&err)
                                };
                                self.handle_turn_end(Err(msg)).await;
                            }
                            if self.in_flight.is_none() && self.queue_is_empty() && self.rotation.hold.is_none() {
                                break;
                            }
                        }
                    }
                }
                Ok(()) = policy_rx.changed() => {}
                _ = async {
                    match idle_deadline {
                        Some(at) => tokio::time::sleep_until(at).await,
                        None => std::future::pending().await,
                    }
                } => {
                    if self.try_idle_retire().await {
                        break;
                    }
                }
                _ = hold_tick.tick(), if self.rotation.hold.is_some() => {
                    self.try_release_hold().await;
                }
            }
        }

        self.teardown_runtime().await;
        (self.on_exit)();
        self.host.announce(Source::Agy, &self.session_id);
        if let Some(reply) = shutdown_reply {
            let _ = reply.send(true);
        }
    }

    fn queue_is_empty(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).queue.is_empty()
    }

    async fn handle_cmd(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Send { message, placement, reply } => {
                if placement.interrupt && self.in_flight.is_some() {
                    let _ = self.runtime.conn.cancel(&self.agent_session_id).await;
                }
                // A user sending a message on a different account lifts a hold.
                if let Some(hold) = &self.rotation.hold {
                    if message.account.as_deref().is_some_and(|acc| acc != hold.account) {
                        self.rotation.hold = None;
                        self.set_holding(false);
                    }
                }
                let (queued, position) = {
                    let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    let busy = guard.active || guard.preparing || self.rotation.hold.is_some();
                    let idx = placement.index(0, guard.queue.len());
                    guard.queue.insert(idx, message);
                    (busy, busy.then_some(idx + 1))
                };
                let _ = reply.send(Ok(Sent {
                    queued,
                    position,
                    interrupted: placement.interrupt && self.in_flight.is_some(),
                }));
                if self.in_flight.is_none() && self.rotation.hold.is_none() {
                    self.pump().await;
                }
            }
            Cmd::DropQueued { qid, reply } => {
                let outcome = {
                    let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(pos) = guard.queue.iter().position(|m| m.id == qid) {
                        guard.queue.remove(pos);
                        QueueOutcome::Done
                    } else {
                        QueueOutcome::Unknown
                    }
                };
                let _ = reply.send(outcome);
            }
            Cmd::SteerQueued { qid, reply } => {
                let found = {
                    let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(pos) = guard.queue.iter().position(|m| m.id == qid) {
                        if let Some(msg) = guard.queue.remove(pos) {
                            guard.queue.push_front(msg);
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                };
                if found {
                    if self.rotation.hold.is_some() {
                        self.rotation.hold = None;
                        self.set_holding(false);
                    }
                    if self.in_flight.is_some() {
                        let _ = self.runtime.conn.cancel(&self.agent_session_id).await;
                    } else {
                        self.pump().await;
                    }
                    let _ = reply.send(QueueOutcome::Done);
                } else {
                    let _ = reply.send(QueueOutcome::Unknown);
                }
            }
            Cmd::Interrupt => {
                if self.in_flight.is_some() {
                    let _ = self.runtime.conn.cancel(&self.agent_session_id).await;
                }
            }
            Cmd::PermissionPicked { permission } => {
                let want_turbo = permission == TURBO_PERMISSION;
                if want_turbo != self.turbo && self.in_flight.is_none() {
                    if let Err(error) = self.respawn(self.account_id.clone(), want_turbo, false, false).await {
                        let error = self.host.redact(&error.to_string());
                        self.append_records(&[Record::Error { message: &error }.stamped()]).await;
                        self.host.poke_feed(Source::Agy, &self.session_id);
                    }
                }
            }
            Cmd::RespondPermission {
                request_id,
                reply_action,
                by,
                reply,
            } => {
                let outcome = self.resolve_permission(&request_id, reply_action, by).await;
                let _ = reply.send(outcome);
            }
            Cmd::RecheckHold => {
                self.try_release_hold().await;
            }
            // Acted on at the top of `Driver::run` by `try_renew_mcp`.
            Cmd::Woken => {}
            Cmd::Shutdown { .. } => {}
        }
    }

    async fn pump(&mut self) {
        if self.fatal.is_some() || self.in_flight.is_some() || self.rotation.hold.is_some() {
            return;
        }
        let next = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(msg) = guard.queue.pop_front() else {
                return;
            };
            guard.preparing = true;
            msg
        };

        // Check if session account binding, Turbo flag, or extra MCP servers
        // changed (or proxy lease expired). Loop to catch any MCP config change
        // that arrives while `respawn` is running.
        let desired_account = match &next.account {
            Some(explicit) => Some(explicit.clone()),
            None => self
                .host
                .accounts
                .session_account_id_for(&self.session_id, AccountProvider::Agy)
                .await
                .or_else(|| self.account_id.clone()),
        };
        let desired_turbo = next
            .permission
            .as_deref()
            .map(|p| p == TURBO_PERMISSION)
            .unwrap_or(self.turbo);

        for _ in 0..MAX_RESPAWNS_PER_TURN {
            let account_changed = desired_account != self.account_id;
            let turbo_changed = desired_turbo != self.turbo;
            if !account_changed && !turbo_changed && !self.mcp_due() {
                break;
            }
            if let Err(error) = self
                .respawn(desired_account.clone(), desired_turbo, account_changed, true)
                .await
            {
                self.finish_failed(&next, &error.to_string()).await;
                return;
            }
        }

        if self.idle.guard.needs_startup_capture() {
            let captured = match (self.runtime.process.pid(), self.runs.upgrade()) {
                (Some(pid), Some(runs)) => {
                    droppen_provider::children::capture_startup_children(&runs.process_cache, pid).await
                }
                _ => None,
            };
            self.idle.guard.record_startup_children(captured);
        }
        self.idle.guard.on_busy();

        // Apply model, effort, and permission mode if requested.
        if let Err(error) = self.configure_turn(&next).await {
            self.finish_failed(&next, &error.to_string()).await;
            return;
        }

        // Write user record unless this is an internal rotation continuation.
        if !next.is_continuation {
            self.append_records(&[Record::User {
                text: &next.text,
                images: &next.images,
                files: &next.files,
            }
            .stamped()])
            .await;
        }

        // Build ACP prompt content blocks matching the agent's advertised capabilities.
        let caps = self.runtime.conn.prompt_capabilities();
        let content = match build_prompt_blocks(&self.host.paths, &next.text, &next.images, &next.files, &caps).await {
            Ok(content) => content,
            Err(reason) => {
                self.finish_failed(&next, &reason).await;
                return;
            }
        };

        let started_at = iso8601(SystemTime::now());
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.preparing = false;
            guard.active = true;
            guard.turns += 1;
            guard.turn_started_at = Some(started_at.clone());
            guard.injection = Some(Injection::running(started_at));
        }

        if let Err(error) = self.runtime.conn.prompt(&self.agent_session_id, content).await {
            self.in_flight = Some(next);
            Box::pin(self.handle_turn_end(Err(error.to_string()))).await;
            return;
        }
        self.in_flight = Some(next);
    }

    pub(super) async fn set_category_option(&mut self, cat: &str, label: &str, wanted: &str) -> Result<bool, InjectError> {
        let (cfg_id, current) = {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            option_for(&guard.options, cat)
                .map(|o| (o.id.clone(), o.current_value.clone()))
                .unwrap_or_default()
        };
        if cfg_id.is_empty() || current.as_deref() == Some(wanted) {
            return Ok(false);
        }
        let updated = tokio::time::timeout(
            CONFIG_TIMEOUT,
            self.runtime.conn.set_config_option(&self.agent_session_id, &cfg_id, wanted),
        )
        .await
        .map_err(|_| InjectError::message(format!("timed out switching Antigravity {label}")))??;
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let State { options, modes, .. } = &mut *guard;
        *options = updated;
        droppen_acp::options::sync_modes_from_options(options, modes);
        Ok(true)
    }

    async fn configure_turn(&mut self, msg: &Message) -> Result<(), InjectError> {
        let mut changed = false;
        if let Some(model) = msg.model.as_deref() {
            changed |= self.set_category_option(category::MODEL, "model", model).await?;
        }
        if let Some(effort) = msg.effort.as_deref() {
            changed |= self.set_category_option(category::THOUGHT_LEVEL, "effort", effort).await?;
        }
        if let Some(permission) = msg.permission.as_deref().filter(|p| *p != TURBO_PERMISSION) {
            let has_mode_option = option_for(&self.state.lock().unwrap_or_else(|e| e.into_inner()).options, category::MODE).is_some();
            if has_mode_option {
                changed |= self.set_category_option(category::MODE, "permission mode", permission).await?;
            } else {
                changed |= self.set_legacy_mode(permission).await;
            }
        }
        if changed {
            let (model, effort, permission) = {
                let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                (guard.current_model(), guard.current_effort(), guard.current_permission())
            };
            self.append_records(&[Record::Config {
                model: model.as_deref(),
                effort: effort.as_deref(),
                permission: permission.as_deref(),
            }
            .stamped()])
            .await;
        }
        Ok(())
    }

    async fn handle_turn_end(&mut self, result: Result<droppen_acp::protocol::PromptResponse, String>) {
        let flushed = self.translator.flush();
        self.append_records(&flushed).await;

        let finished_msg = self.in_flight.take();
        let current_model = self.state.lock().unwrap_or_else(|e| e.into_inner()).current_model();
        let finished_at = iso8601(SystemTime::now());
        self.idle.since = Instant::now();

        match result {
            Ok(resp) => {
                let stop = resp.stop_reason.as_str();
                self.append_records(&[Record::TurnEnd { stop_reason: stop }.stamped()]).await;
                let interrupted = stop == "cancelled";
                {
                    let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    guard.active = false;
                    guard.preparing = false;
                    let started_at = guard.turn_started_at.clone().unwrap_or_else(|| finished_at.clone());
                    guard.injection = Some(Injection::finished(started_at, finished_at, None, interrupted));
                }
                if let Some(account_id) = self.account_id.as_deref() {
                    self.host.credential_accepted(account_id, &self.session_id);
                }
                self.notify_turn(InjectionRunState::Ok, None, interrupted);
                if !interrupted {
                    self.maybe_rotate_ahead(current_model.as_deref()).await;
                }
                if self.fatal.is_none() {
                    self.pump().await;
                }
            }
            Err(raw_error) => {
                let error = self.host.redact(&raw_error);
                let verdict = classify_agy_error(&error, current_model.as_deref());
                let switches = finished_msg.as_ref().map_or(0, |m| m.switches);

                // Record limit observation (both stored accounts and local:agy).
                if let Some(verdict) = &verdict {
                    let key = rest::account_key(self.account_id.as_deref(), AccountProvider::Agy);
                    self.host.record_limit(Observation {
                        account_id: key,
                        session_id: Some(self.session_id.clone()),
                        source: "agy:prompt",
                        model: current_model.clone(),
                        verdict: verdict.clone(),
                        raw: error.clone(),
                        reason: String::new(),
                        may_rest: true,
                    });
                }

                // Attempt automatic account rotation if this was a rotating limit
                // on a pooled AGY account.
                if let Some(verdict) = &verdict {
                    if self.try_rotate_after_limit(verdict, current_model.as_deref(), switches, finished_msg.as_ref()).await {
                        return;
                    }
                }

                self.append_records(&[Record::Error { message: &error }.stamped()]).await;
                {
                    let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    guard.active = false;
                    guard.preparing = false;
                    let started_at = guard.turn_started_at.clone().unwrap_or_else(|| finished_at.clone());
                    guard.injection = Some(Injection::finished(started_at, finished_at, Some(error.clone()), false));
                }
                self.notify_turn(InjectionRunState::Failed, Some(error), false);
                if self.fatal.is_none() {
                    self.pump().await;
                }
            }
        }
    }

    async fn finish_failed(&mut self, msg: &Message, error: &str) {
        let error = self.host.redact(error);
        self.host.note_receipt(
            Source::Agy,
            &self.session_id,
            &msg.id,
            droppen_sessions::delivery::ReceiptStatus::Failed,
        );
        self.append_records(&[Record::Error { message: &error }.stamped()]).await;
        let finished_at = iso8601(SystemTime::now());
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.active = false;
            guard.preparing = false;
            guard.injection = Some(Injection::finished(finished_at.clone(), finished_at, Some(error.clone()), false));
        }
        self.notify_turn(InjectionRunState::Failed, Some(error), false);
    }

    fn apply_config_update(&mut self, update: &droppen_acp::protocol::SessionUpdate) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let State { options, modes, .. } = &mut *guard;
        droppen_acp::options::apply_config_session_update(options, modes, update);
    }

    async fn handle_incoming_permission(&mut self, incoming: IncomingPermission) {
        let host = self.host.clone();
        let state = &self.state;
        self.pending_permissions.open_and_announce(
            &self.host,
            Source::Agy,
            &self.session_id,
            incoming,
            move |s| host.redact(s),
            |next| state.lock().unwrap_or_else(|e| e.into_inner()).permission = next,
        );
    }

    async fn resolve_permission(&mut self, request_id: &str, reply_action: PermissionReply, by: Option<String>) -> PermissionOutcome {
        let state = &self.state;
        self.pending_permissions.resolve_and_announce(
            &self.host,
            Source::Agy,
            &self.session_id,
            request_id,
            reply_action,
            by,
            |next| state.lock().unwrap_or_else(|e| e.into_inner()).permission = next,
        )
    }

    pub(super) async fn cancel_all_permissions(&mut self) {
        let state = &self.state;
        self.pending_permissions.cancel_all_and_announce(
            &self.host,
            Source::Agy,
            &self.session_id,
            |next| state.lock().unwrap_or_else(|e| e.into_inner()).permission = next,
        );
    }

    pub(super) async fn append_records(&mut self, records: &[Value]) {
        self.transcript.append(records).await;
    }

    pub(super) fn notify_turn(&self, outcome: InjectionRunState, error: Option<String>, interrupted: bool) {
        if let Some(alerts) = self.host.alerts.get() {
            let driver = self
                .runs
                .upgrade()
                .map(|runs| self.host.driver_states_of(runs.as_ref()))
                .unwrap_or_default();
            alerts.turn(
                self.host.paths.clone(),
                Source::Agy,
                self.session_id.clone(),
                outcome,
                error,
                interrupted,
                driver,
            );
        }
    }
}
