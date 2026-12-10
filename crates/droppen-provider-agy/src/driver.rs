//! One Antigravity (`agy`) session driver: manages the `agy acp` child
//! process, message queue, tool permissions, Turbo mode, transcript recording,
//! rate-limit detection, hold queue, and automatic / ahead-of-limit account
//! rotation.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

mod idle;
mod mcp;

use droppen_accounts::rest::{self, Observation};
use droppen_accounts::rotation::{self, Near};
use droppen_accounts::store::AccountProvider;
use droppen_acp::client::{Client, IncomingPermission};
use droppen_acp::conn::{Conn, Event};
use droppen_acp::permissions::PermissionQueue;
use droppen_acp::protocol::{category, option_for, ConfigOption, SessionModes};
use droppen_acp::runtime::{build_prompt_blocks, Process, StderrTail, Transcript};
use droppen_acp::transcript::{recent_handoff_context, Record, Translator};
use droppen_base::time::iso8601;
use droppen_http::openapi_ext::Nullable;
use droppen_provider::idle_exit::IdleChildGuard;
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

pub(super) const CONFIG_TIMEOUT: Duration = if cfg!(test) { Duration::from_secs(5) } else { Duration::from_secs(60) };
pub(super) const TURBO_FLAG: &str = "--dangerously-skip-permissions";
pub(super) const TURBO_MODE: &str = "auto";
const HANDOFF_CONTEXT_CHARS: usize = 6_000;
const MAX_RESPAWNS_PER_TURN: usize = 4;

/// One queued user message or internal rotation continuation.
#[derive(Clone, Debug)]
pub(crate) struct Message {
    pub(crate) id: String,
    pub(crate) text: String,
    pub(crate) images: Vec<String>,
    pub(crate) files: Vec<String>,
    pub(crate) model: Option<String>,
    pub(crate) effort: Option<String>,
    pub(crate) permission: Option<String>,
    pub(crate) account: Option<String>,
    pub(crate) switches: u8,
    pub(crate) is_continuation: bool,
}

/// Snapshot of driver state readable without awaiting the driver task.
#[derive(Clone, Debug, Default)]
pub(crate) struct State {
    pub(crate) active: bool,
    pub(crate) preparing: bool,
    pub(crate) turns: u64,
    pub(crate) turn_started_at: Option<String>,
    pub(crate) queue: VecDeque<Message>,
    pub(crate) injection: Option<Injection>,
    pub(crate) options: Vec<ConfigOption>,
    pub(crate) modes: Option<SessionModes>,
    pub(crate) available_models: Vec<String>,
    pub(crate) permission: Option<String>,
    pub(crate) turbo: bool,
    pub(crate) account_id: Option<String>,
    pub(crate) holding: bool,
}

impl State {
    pub(crate) fn opened(
        options: Vec<ConfigOption>,
        modes: Option<SessionModes>,
        available_models: Vec<String>,
        turbo: bool,
        account_id: Option<String>,
    ) -> Self {
        Self {
            options,
            modes,
            available_models,
            turbo,
            account_id,
            ..Self::default()
        }
    }

    pub(crate) fn current_model(&self) -> Option<String> {
        option_for(&self.options, category::MODEL).and_then(|opt| opt.current_value.clone())
    }

    pub(crate) fn current_effort(&self) -> Option<String> {
        option_for(&self.options, category::THOUGHT_LEVEL).and_then(|opt| opt.current_value.clone())
    }

    pub(crate) fn current_permission(&self) -> Option<String> {
        if self.turbo {
            return Some(TURBO_PERMISSION.to_string());
        }
        droppen_acp::options::current_mode(&self.options, self.modes.as_ref())
    }
}

pub(crate) enum Cmd {
    Send {
        message: Message,
        placement: Placement,
        reply: oneshot::Sender<Result<Sent, InjectError>>,
    },
    DropQueued {
        qid: String,
        reply: oneshot::Sender<QueueOutcome>,
    },
    SteerQueued {
        qid: String,
        reply: oneshot::Sender<QueueOutcome>,
    },
    Interrupt,
    PermissionPicked {
        permission: String,
    },
    RespondPermission {
        request_id: String,
        reply_action: PermissionReply,
        by: Option<String>,
        reply: oneshot::Sender<PermissionOutcome>,
    },
    RecheckHold,
    Woken,
    Shutdown {
        only_if_idle: bool,
        reply: oneshot::Sender<bool>,
    },
}

/// Returned by [`Handle::try_send`] when the driver exited before taking the
/// message (for instance after retiring cleanly on idle or MCP refresh).
pub(crate) struct SendStopped;

/// Handle held by [`crate::AgyRuns`] to talk to a live session driver.
#[derive(Clone)]
pub(crate) struct Handle {
    tx: mpsc::UnboundedSender<Cmd>,
    state: Arc<Mutex<State>>,
    mcp_refresh: Arc<AtomicBool>,
}

impl Handle {
    pub(crate) fn new(tx: mpsc::UnboundedSender<Cmd>, state: Arc<Mutex<State>>) -> Self {
        Self {
            tx,
            state,
            mcp_refresh: Arc::new(AtomicBool::new(false)),
        }
    }

    pub(crate) fn is_alive(&self) -> bool {
        !self.tx.is_closed()
    }

    pub(crate) fn shares(&self, state: &Arc<Mutex<State>>) -> bool {
        Arc::ptr_eq(&self.state, state)
    }

    pub(crate) fn state(&self) -> ResidentState {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let phase = if guard.active {
            Phase::Working
        } else if guard.preparing {
            Phase::Starting
        } else {
            Phase::Idle
        };
        ResidentState {
            phase,
            stalled: false,
            queued: guard.queue.len(),
            queued_messages: guard
                .queue
                .iter()
                .filter(|m| !m.is_continuation)
                .map(|m| droppen_sessions::QueuedMessage {
                    id: m.id.clone(),
                    text: droppen_base::text::clip(&m.text, 200),
                    steered: false,
                })
                .collect(),
            background: 0,
            tasks: Vec::new(),
            awaiting_background: false,
            turn_started_at: guard.turn_started_at.clone(),
            question: None,
            permission: guard.permission.clone(),
            model: guard.current_model(),
            turbo: Some(TurboLive {
                on: guard.turbo,
                wanted: guard.turbo,
                unavailable: false,
                mode: Nullable(guard.current_permission()),
            }),
        }
    }

    pub(crate) fn injection(&self) -> Option<Injection> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).injection.clone()
    }

    pub(crate) fn model_and_effort(&self) -> (Option<String>, Option<String>) {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        (guard.current_model(), guard.current_effort())
    }

    pub(crate) async fn try_send(
        &self,
        message: Message,
        placement: Placement,
    ) -> Result<Result<Sent, InjectError>, SendStopped> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Cmd::Send { message, placement, reply })
            .map_err(|_| SendStopped)?;
        rx.await.map_err(|_| SendStopped)
    }

    pub(crate) async fn send(&self, message: Message, placement: Placement) -> Result<Sent, InjectError> {
        self.try_send(message, placement)
            .await
            .map_err(|_| InjectError::message("session driver stopped"))?
    }

    pub(crate) async fn drop_queued(&self, qid: &str) -> QueueOutcome {
        let (reply, rx) = oneshot::channel();
        if self.tx.send(Cmd::DropQueued { qid: qid.to_owned(), reply }).is_err() {
            return QueueOutcome::NoResident;
        }
        rx.await.unwrap_or(QueueOutcome::NoResident)
    }

    pub(crate) async fn steer_queued(&self, qid: &str) -> QueueOutcome {
        let (reply, rx) = oneshot::channel();
        if self.tx.send(Cmd::SteerQueued { qid: qid.to_owned(), reply }).is_err() {
            return QueueOutcome::NoResident;
        }
        rx.await.unwrap_or(QueueOutcome::NoResident)
    }

    pub(crate) fn interrupt(&self) -> bool {
        self.tx.send(Cmd::Interrupt).is_ok()
    }

    pub(crate) fn permission_picked(&self, permission: &str) {
        let _ = self.tx.send(Cmd::PermissionPicked {
            permission: permission.to_owned(),
        });
    }

    pub(crate) async fn respond_permission(&self, request_id: &str, reply_action: PermissionReply, by: Option<String>) -> PermissionOutcome {
        let (reply, rx) = oneshot::channel();
        if self
            .tx
            .send(Cmd::RespondPermission {
                request_id: request_id.to_owned(),
                reply_action,
                by,
                reply,
            })
            .is_err()
        {
            return PermissionOutcome::NoResident;
        }
        rx.await.unwrap_or(PermissionOutcome::NoResident)
    }

    pub(crate) fn recheck_hold(&self) {
        let _ = self.tx.send(Cmd::RecheckHold);
    }

    /// Request the driver to shut down ONLY if currently idle. Returns `None`
    /// if the driver has already exited.
    pub(crate) fn request_idle_shutdown(&self) -> Option<oneshot::Receiver<bool>> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Cmd::Shutdown {
                only_if_idle: true,
                reply,
            })
            .ok()?;
        Some(rx)
    }

    #[cfg(test)]
    pub(crate) async fn shutdown(&self) {
        let (reply, rx) = oneshot::channel();
        if self
            .tx
            .send(Cmd::Shutdown {
                only_if_idle: false,
                reply,
            })
            .is_ok()
        {
            let _ = rx.await;
        }
    }
}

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
    pub(crate) perms_rx: mpsc::UnboundedReceiver<IncomingPermission>,
    pub(crate) process: Process,
    pub(crate) stderr: StderrTail,
    pub(crate) client: Arc<Client>,
    pub(crate) conn: Conn,
    pub(crate) account_id: Option<String>,
    pub(crate) turbo: bool,
    pub(crate) mcp_lease: Option<Arc<dyn McpLease>>,
    pub(crate) mcp_refresh: Arc<AtomicBool>,
    pub(crate) on_exit: Box<dyn FnOnce() + Send + Sync>,
}

/// Live session driver owning one `agy acp` process and orchestrating turns,
/// permissions, Turbo, transcript writes, and account rotation.
pub(crate) struct Driver {
    pub(crate) session_id: String,
    pub(crate) agent_session_id: String,
    pub(crate) workdir: PathBuf,
    pub(crate) transcript: Transcript,
    pub(crate) host: Arc<RunHost>,
    pub(crate) runs: std::sync::Weak<crate::AgyRuns>,
    pub(crate) state: Arc<Mutex<State>>,
    pub(crate) cmds: mpsc::UnboundedReceiver<Cmd>,
    pub(crate) perms_rx: mpsc::UnboundedReceiver<IncomingPermission>,
    pub(crate) process: Process,
    pub(crate) stderr: StderrTail,
    pub(crate) client: Arc<Client>,
    pub(crate) conn: Conn,
    pub(crate) translator: Translator,
    pub(crate) account_id: Option<String>,
    pub(crate) turbo: bool,
    pub(crate) on_exit: Box<dyn FnOnce() + Send + Sync>,
    pub(super) pending_permissions: PermissionQueue,
    pub(super) in_flight: Option<Message>,
    pub(super) hold: Option<Hold>,
    ahead_noted: Option<String>,
    pub(super) idle_since: Instant,
    pub(super) idle_guard: IdleChildGuard,
    pub(super) mcp_lease: Option<Arc<dyn McpLease>>,
    pub(super) mcp_refresh: Arc<AtomicBool>,
    pub(super) fatal: bool,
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
            perms_rx: init.perms_rx,
            process: init.process,
            stderr: init.stderr,
            client: init.client,
            conn: init.conn,
            translator: Translator::default(),
            account_id: init.account_id,
            turbo: init.turbo,
            on_exit: init.on_exit,
            pending_permissions: PermissionQueue::default(),
            in_flight: None,
            hold: None,
            ahead_noted: None,
            idle_since: Instant::now(),
            idle_guard: IdleChildGuard::new(false),
            mcp_lease: init.mcp_lease,
            mcp_refresh: init.mcp_refresh,
            fatal: false,
        }
    }

    pub(crate) async fn run(mut self) {
        let mut policy_rx = droppen_provider::idle_exit::subscribe();
        let mut hold_tick = tokio::time::interval(Duration::from_secs(5));
        hold_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut shutdown_reply: Option<oneshot::Sender<bool>> = None;

        loop {
            if self.fatal {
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
                perm = self.perms_rx.recv() => {
                    if let Some(incoming) = perm {
                        self.handle_incoming_permission(incoming).await;
                    }
                }
                event = self.conn.events.recv() => {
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
                                let err = self.stderr.text();
                                let msg = if err.is_empty() {
                                    "Antigravity exited during the turn".to_string()
                                } else {
                                    self.host.redact(&err)
                                };
                                self.handle_turn_end(Err(msg)).await;
                            }
                            if self.in_flight.is_none() && self.queue_is_empty() && self.hold.is_none() {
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
                _ = hold_tick.tick(), if self.hold.is_some() => {
                    self.try_release_hold().await;
                }
            }
        }

        self.cancel_all_permissions().await;
        self.client.kill_all();
        self.conn.close().await;
        self.process.kill().await;
        self.mcp_lease = None;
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
                    let _ = self.conn.cancel(&self.agent_session_id).await;
                }
                // A user sending a message on a different account lifts a hold.
                if let Some(hold) = &self.hold {
                    if message.account.as_deref().is_some_and(|acc| acc != hold.account) {
                        self.hold = None;
                        self.set_holding(false);
                    }
                }
                let (queued, position) = {
                    let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    let busy = guard.active || guard.preparing || self.hold.is_some();
                    let idx = placement.index(0, guard.queue.len());
                    guard.queue.insert(idx, message);
                    (busy, busy.then_some(idx + 1))
                };
                let _ = reply.send(Ok(Sent {
                    queued,
                    position,
                    interrupted: placement.interrupt && self.in_flight.is_some(),
                }));
                if self.in_flight.is_none() && self.hold.is_none() {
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
                    if self.hold.is_some() {
                        self.hold = None;
                        self.set_holding(false);
                    }
                    if self.in_flight.is_some() {
                        let _ = self.conn.cancel(&self.agent_session_id).await;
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
                    let _ = self.conn.cancel(&self.agent_session_id).await;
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
        if self.fatal || self.in_flight.is_some() || self.hold.is_some() {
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

        if self.idle_guard.needs_startup_capture() {
            let captured = match (self.process.pid(), self.runs.upgrade()) {
                (Some(pid), Some(runs)) => {
                    droppen_provider::children::capture_startup_children(&runs.process_cache, pid).await
                }
                _ => None,
            };
            self.idle_guard.record_startup_children(captured);
        }
        self.idle_guard.on_busy();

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
        let caps = self.conn.prompt_capabilities();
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

        if let Err(error) = self.conn.prompt(&self.agent_session_id, content).await {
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
        let updated = tokio::time::timeout(CONFIG_TIMEOUT, self.conn.set_config_option(&self.agent_session_id, &cfg_id, wanted))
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
                let _ = tokio::time::timeout(CONFIG_TIMEOUT, self.conn.set_mode(&self.agent_session_id, permission)).await;
                changed = true;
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
        self.idle_since = Instant::now();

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
                if !self.fatal {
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
                if !self.fatal {
                    self.pump().await;
                }
            }
        }
    }

    async fn try_rotate_after_limit(
        &mut self,
        verdict: &droppen_accounts::limits::Verdict,
        current_model: Option<&str>,
        switches: u8,
        failed_msg: Option<&Message>,
    ) -> bool {
        let Some(from_id) = self.account_id.clone() else {
            return false;
        };
        // Already holding against this account: suppress duplicate hold decisions,
        // keeping only a later reset time if reported.
        if let Some(hold) = self.hold.as_mut().filter(|hold| hold.account == from_id) {
            if verdict.until_ms.is_some_and(|until| hold.until_ms.is_none_or(|held| until > held)) {
                hold.until_ms = verdict.until_ms;
            }
            return false;
        }
        let family = agy_model_family(current_model);
        let Some((from_ref, hit, choice)) = plan_after_limit(
            &self.host,
            AccountProvider::Agy,
            &self.session_id,
            &from_id,
            verdict,
            family,
            switches,
            rest::now_ms(),
        )
        .await
        else {
            return false;
        };
        let outcome = match choice {
            Choice::Switch(to_ref) => {
                if self
                    .execute_account_switch(&from_ref, &to_ref, &hit, RotationTrigger::Limit, None, switches, failed_msg)
                    .await
                {
                    return true;
                }
                if self.fatal {
                    return false;
                }
                RotationOutcome::NoCandidate
            }
            Choice::Nowhere(outcome) => outcome,
        };
        self.enter_hold(from_ref, &hit, switches, outcome).await;
        true
    }

    async fn maybe_rotate_ahead(&mut self, current_model: Option<&str>) {
        let Some(from_id) = self.account_id.clone() else { return };
        let Some(threshold) = rotation::ahead_threshold_from_env() else { return };
        if self.hold.is_some() || self.client.has_running_terminals() {
            return;
        }
        let family = agy_model_family(current_model);
        let Some((from_ref, to_ref, near)) = plan_ahead_switch(
            &self.host,
            AccountProvider::Agy,
            &self.session_id,
            &from_id,
            family,
            threshold,
            false,
            &mut self.ahead_noted,
            rest::now_ms(),
        )
        .await
        else {
            return;
        };
        let hit = LimitHit::new(near.class, &near.scope, near.resets_at_ms);
        let _ = self
            .execute_account_switch(
                &from_ref,
                &to_ref,
                &hit,
                RotationTrigger::Ahead,
                Some(&near),
                0,
                None,
            )
            .await;
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_account_switch(
        &mut self,
        from: &AccountRef,
        to: &AccountRef,
        hit: &LimitHit,
        trigger: RotationTrigger,
        ahead: Option<&Near>,
        switches: u8,
        failed_msg: Option<&Message>,
    ) -> bool {
        if let Err(error) = self
            .host
            .accounts
            .bind_session_account(&self.session_id, Some(&to.id), AccountProvider::Agy)
            .await
        {
            tracing::warn!(session = %self.session_id, %error, "cannot rebind AGY session during rotation");
            return false;
        }
        if let Err(error) = self.respawn(Some(to.id.clone()), self.turbo, true, false).await {
            tracing::warn!(session = %self.session_id, %error, "cannot respawn AGY process on target account");
            let _ = self
                .host
                .accounts
                .bind_session_account(&self.session_id, Some(&from.id), AccountProvider::Agy)
                .await;
            return false;
        }

        let (decision, notice_text) = build_switch_decision(&self.session_id, from, to, hit, 0, trigger, ahead);
        self.append_records(&[Record::Notice { message: &notice_text }.stamped()]).await;
        record_decision_and_alert(&self.host, Source::Agy, &decision, &notice_text);

        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.active = false;
            guard.preparing = false;
            for queued in &mut guard.queue {
                queued.account = Some(to.id.clone());
            }
        }

        // For a limit hit, push a continuation carrying recent context so the
        // new account finishes the interrupted turn seamlessly.
        if trigger == RotationTrigger::Limit {
            let mut prompt = rotation::continuation_prompt(&from.label, &to.label, &hit.reason, hit.until.as_deref(), &[]);
            if let Some(recap) = recent_handoff_context(self.transcript.path(), HANDOFF_CONTEXT_CHARS).await {
                prompt.push_str("\n\nRecent conversation context before account switch:\n");
                prompt.push_str(&recap);
            }
            if let Some(failed) = failed_msg {
                if !failed.is_continuation && !failed.text.trim().is_empty() {
                    prompt.push_str("\n\nLast user request to complete:\n");
                    prompt.push_str(failed.text.trim());
                }
            }
            let cont = Message {
                id: droppen_provider::common::new_uuid(),
                text: prompt,
                images: Vec::new(),
                files: Vec::new(),
                model: failed_msg.and_then(|m| m.model.clone()),
                effort: failed_msg.and_then(|m| m.effort.clone()),
                permission: failed_msg.and_then(|m| m.permission.clone()),
                account: Some(to.id.clone()),
                switches: switches.saturating_add(1),
                is_continuation: true,
            };
            self.state.lock().unwrap_or_else(|e| e.into_inner()).queue.push_front(cont);
            self.pump().await;
        }
        true
    }

    async fn enter_hold(
        &mut self,
        from: AccountRef,
        hit: &LimitHit,
        switches: u8,
        outcome: RotationOutcome,
    ) {
        self.hold = Some(Hold::from_limit(&from, hit, switches));
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.active = false;
            guard.preparing = false;
            guard.holding = true;
        }
        let (decision, notice) = build_hold_decision(&self.session_id, &from, hit, outcome);
        self.append_records(&[Record::Notice { message: &notice }.stamped()]).await;
        record_decision_and_alert(&self.host, Source::Agy, &decision, &notice);
    }

    async fn try_release_hold(&mut self) {
        let Some(hold) = self.hold.clone() else { return };
        let current_model = self.state.lock().unwrap_or_else(|e| e.into_inner()).current_model();
        let family = agy_model_family(current_model.as_deref());
        match evaluate_hold(
            &self.host,
            AccountProvider::Agy,
            &self.session_id,
            self.account_id.as_deref(),
            &hold,
            family,
            rest::now_ms(),
        )
        .await
        {
            HoldCheck::StillHolding => {}
            HoldCheck::AccountChanged => {
                self.hold = None;
                self.set_holding(false);
                self.pump().await;
            }
            HoldCheck::Lift => {
                self.hold = None;
                self.set_holding(false);
                if hold.continue_failed {
                    let cont = Message {
                        id: droppen_provider::common::new_uuid(),
                        text: rotation::resumed_prompt(&hold.label),
                        images: Vec::new(),
                        files: Vec::new(),
                        model: None,
                        effort: None,
                        permission: None,
                        account: Some(hold.account.clone()),
                        switches: hold.switches,
                        is_continuation: true,
                    };
                    self.state.lock().unwrap_or_else(|e| e.into_inner()).queue.push_front(cont);
                }
                self.pump().await;
            }
            HoldCheck::Switch(to_ref, hit) => {
                let from_ref = AccountRef {
                    id: hold.account.clone(),
                    label: hold.label.clone(),
                };
                self.hold = None;
                self.set_holding(false);
                if !self
                    .execute_account_switch(&from_ref, &to_ref, &hit, RotationTrigger::Limit, None, hold.switches, None)
                    .await
                    && !self.fatal
                {
                    self.hold = Some(hold);
                    self.set_holding(true);
                }
            }
        }
    }

    fn set_holding(&self, holding: bool) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).holding = holding;
    }

    async fn finish_failed(&mut self, _msg: &Message, error: &str) {
        let error = self.host.redact(error);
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

    fn notify_turn(&self, outcome: InjectionRunState, error: Option<String>, interrupted: bool) {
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
