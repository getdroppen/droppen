//! One Antigravity (`agy`) session driver: manages the `agy acp` child
//! process, message queue, tool permissions, Turbo mode, transcript recording,
//! rate-limit detection, hold queue, and automatic / ahead-of-limit account
//! rotation.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

mod handle;
mod idle;
mod mcp;
mod rotation;
mod soft_limit;
mod stall;
mod steer;
mod turn;

use droppen_accounts::rest::{self, Observation};
use droppen_accounts::store::AccountProvider;
use droppen_acp::client::IncomingPermission;
use droppen_acp::conn::Event;
use droppen_acp::launch::StartedAcp;
use droppen_acp::permissions::PermissionQueue;
use droppen_acp::protocol::{category, option_for};
use droppen_acp::runtime::{build_prompt_blocks, Transcript};
use droppen_acp::transcript::{Record, Translator};
use droppen_base::time::iso8601;
use droppen_provider::models::TURBO_PERMISSION;
use droppen_provider::{
    InjectError, LivePermission, LivePermissionPolicy, McpLease, PermissionOutcome, PermissionReply, QueueOutcome, RunHost, Sent,
};
use droppen_sessions::{Injection, InjectionRunState, Source};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use crate::limits::classify_agy_error;

pub(crate) use handle::{Cmd, Handle, Message, State};
use idle::IdleState;
use mcp::{AgyRuntime, McpRenewal};
use rotation::{RotationAction, RotationState};
use steer::Steers;
use turn::{Finished, TurnState};

/// Source of a dequeued turn's permission mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TurnPermissionSource {
    Message,
    Stored,
}

const CONFIG_TIMEOUT: Duration = Duration::from_secs(60);
const TURBO_FLAG: &str = "--dangerously-skip-permissions";
const TURBO_MODE: &str = "auto";
const MAX_RESPAWNS_PER_TURN: usize = 4;

/// Result of handling the end of a turn in [`Driver::handle_turn_end_inner`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TurnEndOutcome {
    Finished,
    Switched,
    Held,
}

/// What a turn left once it ended, for the end its result takes
/// ([`Driver::finish_turn_ok`], [`Driver::finish_turn_failed`]).
struct Ended {
    /// The message the turn ran.
    message: Message,
    /// What was steered into it.
    steered: Vec<Message>,
    /// It was asked to stop.
    interrupted: bool,
    /// The prompt was never handed off to the agent (`conn.prompt` failed), so
    /// its receipt has not been marked `Sent` yet.
    unsent: bool,
    /// The model it ran on.
    model: Option<String>,
    /// When it ended.
    at: String,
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
    /// Until the message that opened the session is taken, the session reads
    /// as starting. Every driver takes over the place the session took while
    /// it opened, with that message first in [`Self::cmds`]
    /// ([`crate::AgyRuns::spawn_driver`]).
    opening: bool,
    on_exit: Box<dyn FnOnce() + Send + Sync>,
    pending_permissions: PermissionQueue,
    turn: TurnState,
    steers: Steers,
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
            opening: true,
            on_exit: init.on_exit,
            pending_permissions: PermissionQueue::default(),
            turn: TurnState::default(),
            steers: Steers::default(),
            rotation: RotationState::default(),
            idle: IdleState::new(),
            mcp: McpRenewal::new(init.mcp_lease, init.mcp_refresh),
            fatal: None,
        }
    }

    pub(crate) async fn run(mut self) {
        // A session reopened for a message reads as starting until that
        // message, first in line, is taken ([`Self::handle_cmd`]): there is
        // no moment between when it reads as idle.
        let mut policy_rx = droppen_provider::idle_exit::subscribe();
        let mut hold_tick = tokio::time::interval(Duration::from_secs(5));
        hold_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut shutdown_reply: Option<oneshot::Sender<bool>> = None;
        let mut host_dropped = false;
        #[cfg(test)]
        let mut defer_cmds = match self.runs.upgrade() {
            Some(runs) => runs.at_driver_start().await.prepare_start(&self.runtime.conn.events).await,
            None => false,
        };

        loop {
            if let Some(reason) = self.fatal.take() {
                self.fail_remaining_queue(&reason).await;
                break;
            }
            self.steer_next().await;
            if !self.try_renew_mcp() {
                break;
            }
            let idle_deadline = self.next_idle_deadline();
            let interrupt_deadline = self.turn.deadline(self.host.interrupt_step);
            let quiet_due = self.quiet_due();
            let commands_due = self.state.lock().unwrap_or_else(|e| e.into_inner()).commands.due();

            #[cfg(test)]
            let allow_cmds = !defer_cmds;
            #[cfg(not(test))]
            let allow_cmds = true;

            tokio::select! {
                cmd = self.cmds.recv(), if allow_cmds => {
                    match cmd {
                        Some(Cmd::Shutdown { only_if_idle, reply }) => {
                            if only_if_idle && !self.is_idle_for_retirement() {
                                let _ = reply.send(false);
                            } else {
                                shutdown_reply = Some(reply);
                                break;
                            }
                        }
                        Some(other) => {
                            if !self.handle_cmd(other).await {
                                break;
                            }
                        }
                        None => { host_dropped = true; break; }
                    }
                }
                perm = self.runtime.perms_rx.recv() => {
                    if let Some(incoming) = perm {
                        self.handle_incoming_permission(incoming).await;
                    }
                }
                event = self.runtime.conn.events.recv() => {
                    #[cfg(test)]
                    {
                        defer_cmds = false;
                    }
                    match event {
                        Some(Event::Update(note)) => {
                            self.turn.said.note(&note.update);
                            self.turn.stall.note(&note.update);
                            let records = self.translator.update(&note.update);
                            let wrote = !records.is_empty();
                            if wrote {
                                self.append_records(&records).await;
                            }
                            let changed = self.apply_config_update(&note.update);
                            let waiting = self.note_command(&note.update);
                            if wrote || changed || waiting {
                                self.host.poke_feed(Source::Agy, &self.session_id);
                            }
                        }
                        Some(Event::Prompted { id, result }) => {
                            self.prompt_answered(&id, result).await;
                        }
                        Some(Event::Closed) | None => {
                            if !self.handle_closed().await {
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
                _ = async {
                    if let Some(deadline) = interrupt_deadline {
                        tokio::time::sleep_until(deadline.into()).await;
                    }
                }, if self.turn.in_flight.is_some() && interrupt_deadline.is_some() => {
                    let why = self.turn.stall.failure().unwrap_or("Antigravity did not stop after cancel; terminated");
                    self.died(why).await;
                    break;
                }
                _ = async {
                    if let Some(due) = quiet_due {
                        tokio::time::sleep_until(due.into()).await;
                    }
                }, if quiet_due.is_some() => {
                    self.on_quiet().await;
                }
                _ = hold_tick.tick(), if self.rotation.hold.is_some() => {
                    self.try_release_hold().await;
                }
                _ = async {
                    if let Some(due) = commands_due {
                        tokio::time::sleep_until(due.into()).await;
                    }
                }, if commands_due.is_some() => {
                    self.show_waited_commands();
                }
            }
        }

        if !host_dropped && !self.queue_is_empty() {
            self.fail_remaining_queue("Antigravity stopped").await;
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

    /// Handle `Event::Closed` / EOF from the child ACP connection. Returns
    /// `true` only when rate-limit rotation respawned a fresh live child.
    async fn handle_closed(&mut self) -> bool {
        if self.turn.in_flight.is_some() {
            self.runtime.process.kill().await;
            let err = self.runtime.stderr.settled().await;
            let msg = if err.is_empty() {
                "Antigravity exited during the turn".to_string()
            } else {
                self.host.redact(&err)
            };
            if self.handle_turn_end_inner(Err(msg), false, false, false).await == TurnEndOutcome::Switched {
                return true;
            }
            self.rotation.hold = None;
            self.set_holding(false);
            self.cmds.close();
            return false;
        }
        if let Some(hold) = self.rotation.hold.take() {
            self.runtime.process.kill().await;
            self.set_holding(false);
            let err = self
                .host
                .redact(&format!("Antigravity exited while paused on rate limit ({})", hold.label));
            let dropped = self.drain_queued_messages();
            self.append_records(&[Record::Error { message: &err }.stamped()]).await;
            let _ = self.append_dropped_queue_error(&dropped, &err).await;
            let finished_at = iso8601(SystemTime::now());
            {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.active = false;
                guard.preparing = false;
                let started_at = guard
                    .turn_started_at
                    .take()
                    .or_else(|| guard.injection.as_ref().map(|i| i.started_at.clone()))
                    .unwrap_or_else(|| finished_at.clone());
                guard.injection = Some(Injection::finished(started_at, finished_at, Some(err.clone()), false));
            }
            self.host.poke_feed(Source::Agy, &self.session_id);
            self.notify_turn(InjectionRunState::Failed, Some(err), false);
            self.cmds.close();
            return false;
        }
        self.fail_remaining_queue("Antigravity exited").await;
        false
    }

    async fn handle_cmd(&mut self, cmd: Cmd) -> bool {
        match cmd {
            Cmd::Send { message, placement, reply } => {
                if !message.is_continuation {
                    self.host.note_waiting(Source::Agy, &self.session_id, &message.id, &message.text);
                }
                if placement.interrupt && self.turn.in_flight.is_some() {
                    self.turn.stall.stopped_by_somebody();
                    if !self.turn.interrupted {
                        self.cancel_turn().await;
                    }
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
                    // The message that opened the session is what it was
                    // starting for, not behind it.
                    let opened_for = std::mem::take(&mut self.opening);
                    let starting = guard.preparing && !opened_for;
                    let busy = guard.active || starting || self.rotation.hold.is_some();
                    let idx = placement.index(0, guard.queue.len());
                    guard.queue.insert(idx, message);
                    // Behind one on its way into the turn, as `queued_messages` lists them.
                    let ahead = usize::from(guard.steering.is_some()) + idx;
                    (busy, busy.then_some(ahead + 1))
                };
                self.host.poke_feed(Source::Agy, &self.session_id);
                let _ = reply.send(Ok(Sent {
                    queued,
                    position,
                    interrupted: placement.interrupt && self.turn.in_flight.is_some(),
                }));
                if self.turn.in_flight.is_none() && self.rotation.hold.is_none() {
                    self.pump().await;
                }
            }
            Cmd::DropQueued { qid, reply } => {
                let dropped = {
                    let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    guard.queue.iter().position(|m| m.id == qid).and_then(|pos| guard.queue.remove(pos))
                };
                let outcome = if let Some(msg) = dropped {
                    if !msg.is_continuation {
                        self.host.note_failed(Source::Agy, &self.session_id, &msg.id, true);
                    }
                    self.host.poke_feed(Source::Agy, &self.session_id);
                    QueueOutcome::Done
                } else if self.was_steered(&qid) {
                    QueueOutcome::AlreadySteered
                } else {
                    QueueOutcome::Unknown
                };
                let _ = reply.send(outcome);
            }
            // Acted on at the top of `Driver::run` by `steer_next`.
            Cmd::SteerQueued { qid, reply } => self.ask_to_steer(qid, reply),
            Cmd::Interrupt(target_turn) => {
                if self.turn.in_flight.is_some() && self.turn.turn_id == target_turn {
                    if !self.turn.interrupted {
                        self.cancel_turn().await;
                    } else {
                        self.turn.stall.stopped_by_somebody();
                        self.died("Antigravity stopped by force").await;
                        return false;
                    }
                }
            }
            Cmd::PermissionPicked { permission } => {
                let want_turbo = permission == TURBO_PERMISSION;
                if want_turbo != self.turbo && self.turn.in_flight.is_none() {
                    if let Err(error) = self.respawn(self.account_id.clone(), want_turbo, false, false).await {
                        let msg = self.host.redact(&error.to_string());
                        self.append_records(&[Record::Error { message: &msg }.stamped()]).await;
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
        true
    }

    /// Ask `agy acp` to cancel the in-flight turn and arm the escalation deadline.
    async fn cancel_turn(&mut self) {
        self.turn.mark_cancelled();
        // ACP requires cancelling pending permission requests alongside
        // `session/cancel` so the agent unblocks promptly.
        self.cancel_all_permissions().await;
        let _ = self.runtime.conn.cancel(&self.agent_session_id).await;
    }

    async fn pump(&mut self) {
        if self.fatal.is_some() || self.turn.in_flight.is_some() || self.rotation.hold.is_some() {
            return;
        }
        let (mut next, turn_id) = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(msg) = guard.queue.pop_front() else {
                return;
            };
            guard.preparing = true;
            guard.turns += 1;
            (msg, guard.turns)
        };
        if !next.is_continuation {
            self.host.pending().mark_taken(&next.id);
        }
        let permission_source = self.resolve_queued_permission(&mut next);
        self.host.poke_feed(Source::Agy, &self.session_id);

        // Check if session account binding, Turbo flag, or extra MCP servers
        // changed (or proxy lease expired). Loop to catch any MCP config change
        // that arrives while `respawn` is running.
        let desired_account = self.desired_account(&next).await;
        let desired_turbo = self.desired_turbo(&next);

        for _ in 0..MAX_RESPAWNS_PER_TURN {
            let account_changed = desired_account != self.account_id;
            let turbo_changed = desired_turbo != self.turbo;
            if !account_changed && !turbo_changed && !self.mcp_due() {
                break;
            }
            if let Err(error) = self.respawn(desired_account.clone(), desired_turbo, account_changed, true).await {
                self.finish_failed(&next, &error.to_string()).await;
                return;
            }
        }

        if self.idle.guard.needs_startup_capture() {
            let captured = match (self.runtime.process.pid(), self.runs.upgrade()) {
                (Some(pid), Some(runs)) => droppen_provider::children::capture_startup_children(&runs.process_cache, pid).await,
                _ => None,
            };
            self.idle.guard.record_startup_children(captured);
        }
        self.idle.guard.on_busy();

        // Apply model, effort, and permission mode if requested.
        if let Err(error) = self.configure_turn(&next, permission_source).await {
            self.finish_failed(&next, &error.to_string()).await;
            return;
        }

        // Write user record unless this is an internal rotation continuation.
        let user_written = if !next.is_continuation {
            self.append_records(&[Record::User {
                text: &next.text,
                images: &next.images,
                files: &next.files,
            }
            .stamped()])
                .await
        } else {
            true
        };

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
            guard.turn_started_at = Some(started_at.clone());
            guard.injection = Some(Injection::running(started_at));
        }

        let prompt = match self.runtime.conn.prompt(&self.agent_session_id, content).await {
            Ok(prompt) => prompt,
            Err(error) => {
                self.turn.start(next, turn_id, None);
                let _ = Box::pin(self.handle_turn_end_inner(Err(error.to_string()), true, true, true)).await;
                return;
            }
        };
        if !next.is_continuation {
            self.host.note_sent(Source::Agy, &self.session_id, &next.id, user_written);
        }
        self.turn.start(next, turn_id, Some(prompt));
        self.host.poke_feed(Source::Agy, &self.session_id);
    }

    /// The account `message` runs on.
    async fn desired_account(&self, message: &Message) -> Option<String> {
        match &message.account {
            Some(explicit) => Some(explicit.clone()),
            // The machine's own login, which no binding names.
            None if message.pinned_account => None,
            None => self
                .host
                .accounts
                .session_account_id_for(&self.session_id, AccountProvider::Agy)
                .await
                .or_else(|| self.account_id.clone()),
        }
    }

    /// Whether `message` runs under Turbo.
    fn desired_turbo(&self, message: &Message) -> bool {
        message.permission.as_deref().map_or(self.turbo, |permission| permission == TURBO_PERMISSION)
    }

    async fn set_category_option(&mut self, cat: &str, label: &str, wanted: &str) -> Result<bool, InjectError> {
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

    /// Re-check the stored permission pick at dequeue time for a message without
    /// an explicit permission, preserving new-message safe→turbo while tightening
    /// queued messages and never widening a queued message into Turbo.
    fn resolve_queued_permission(&self, next: &mut Message) -> TurnPermissionSource {
        if next.explicit_permission {
            return TurnPermissionSource::Message;
        }
        let live_mode = self.state.lock().unwrap_or_else(|e| e.into_inner()).current_permission();
        match self.host.live_permission(Source::Agy, &self.session_id, None, live_mode.as_deref(), LivePermissionPolicy::ApplyNonWidening) {
            LivePermission::Stored(stored) => {
                next.permission = Some(stored);
                TurnPermissionSource::Stored
            }
            LivePermission::KeepLive => {
                if let Some(enqueued) = next.permission.as_deref() {
                    if droppen_provider::models::is_dangerous_permission(enqueued)
                        && !self.host.picks.get().is_none_or(|picks| picks.matches_permission(Source::Agy, &self.session_id, enqueued))
                    {
                        next.permission = None;
                    }
                }
                TurnPermissionSource::Message
            }
            LivePermission::Explicit(_) => TurnPermissionSource::Message,
        }
    }

    async fn configure_turn(&mut self, msg: &Message, permission_source: TurnPermissionSource) -> Result<(), InjectError> {
        let mut changed = false;
        if let Some(model) = msg.model.as_deref() {
            changed |= self.set_category_option(category::MODEL, "model", model).await?;
        }
        if let Some(effort) = msg.effort.as_deref() {
            changed |= self.set_category_option(category::THOUGHT_LEVEL, "effort", effort).await?;
        }
        if let Some(permission) = msg.permission.as_deref().filter(|p| *p != TURBO_PERMISSION) {
            let (has_mode_option, offered) = {
                let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let mode_option = option_for(&guard.options, category::MODE);
                let offered = if let Some(option) = mode_option {
                    option.accepts(permission)
                } else if let Some(modes) = &guard.modes {
                    modes.accepts(permission)
                } else {
                    false
                };
                (mode_option.is_some(), offered)
            };
            if permission_source == TurnPermissionSource::Stored && !offered {
                // Non-turbo picks already exited Turbo via `respawn` in `pump`,
                // so the live process is safe and we clear the stale pick like
                // cold resume.
                self.host
                    .clear_stale_live_permission(Source::Agy, &self.session_id, "Antigravity", permission);
            } else if has_mode_option {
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
        let _ = self.handle_turn_end_inner(result, true, true, false).await;
    }

    async fn handle_turn_end_inner(
        &mut self,
        result: Result<droppen_acp::protocol::PromptResponse, String>,
        allow_pump: bool,
        allow_hold: bool,
        unsent: bool,
    ) -> TurnEndOutcome {
        self.end_steering().await;
        let Some(Finished { message, steered, interrupted }) = self.finish_turn() else {
            return TurnEndOutcome::Finished;
        };
        self.cancel_all_permissions().await;

        let flushed = self.translator.flush();
        if !flushed.is_empty() {
            self.append_records(&flushed).await;
        }

        let ended = Ended {
            message,
            steered,
            interrupted,
            unsent,
            model: self.state.lock().unwrap_or_else(|e| e.into_inner()).current_model(),
            at: iso8601(SystemTime::now()),
        };
        self.idle.since = Instant::now();

        match result {
            // A turn that ended on Antigravity's quota banner did not answer:
            // it is the limit a failed prompt would have been, said as the
            // reply.
            Ok(resp) => match self.quota_refusal(resp.stop_reason.as_str(), ended.model.as_deref()) {
                Some(banner) => {
                    self.append_records(&[Record::TurnEnd {
                        stop_reason: resp.stop_reason.as_str(),
                    }
                    .stamped()])
                        .await;
                    self.finish_turn_failed(banner, true, ended, allow_pump, allow_hold).await
                }
                None => self.finish_turn_ok(resp, ended, allow_pump).await,
            },
            Err(raw_error) => self.finish_turn_failed(raw_error, false, ended, allow_pump, allow_hold).await,
        }
    }

    /// The end of a turn that answered.
    async fn finish_turn_ok(&mut self, resp: droppen_acp::protocol::PromptResponse, ended: Ended, allow_pump: bool) -> TurnEndOutcome {
        let stop = resp.stop_reason.as_str();
        self.append_records(&[Record::TurnEnd { stop_reason: stop }.stamped()]).await;
        self.rotation.forget_requests();
        let interrupted = stop == "cancelled";
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.active = false;
            guard.preparing = false;
            let started_at = guard.turn_started_at.take().unwrap_or_else(|| ended.at.clone());
            guard.injection = Some(Injection::finished(started_at, ended.at, None, interrupted));
        }
        self.host.poke_feed(Source::Agy, &self.session_id);
        if let Some(account_id) = self.account_id.as_deref() {
            self.host.credential_accepted(account_id, &self.session_id);
        }
        self.notify_turn(InjectionRunState::Ok, None, interrupted);
        if !interrupted {
            self.maybe_rotate_ahead(ended.model.as_deref()).await;
        }
        if allow_pump && self.fatal.is_none() {
            Box::pin(self.pump()).await;
        }
        TurnEndOutcome::Finished
    }

    /// The end of a turn that failed with `raw_error`, or that ended on
    /// Antigravity's quota banner (`said`), already in the transcript as what
    /// the turn said: a limit goes to rotation, which may move or hold the
    /// session.
    async fn finish_turn_failed(&mut self, raw_error: String, said: bool, ended: Ended, allow_pump: bool, allow_hold: bool) -> TurnEndOutcome {
        let Ended {
            message: finished_msg,
            steered,
            interrupted: was_interrupted,
            unsent,
            model: current_model,
            at: finished_at,
        } = ended;
        let unsent_qid = (unsent && !finished_msg.is_continuation).then_some(finished_msg.id.as_str());
        let error = self.host.redact(&raw_error);
        // Unsent prompt errors only come from `droppen_acp::conn`'s fixed
        // transport/close errors, never an agent quota reply.
        let verdict = (!unsent).then(|| classify_agy_error(&error, current_model.as_deref())).flatten();
        let switches = finished_msg.switches;

        // Record limit observation (both stored accounts and local:agy).
        if let Some(verdict) = &verdict {
            let key = rest::account_key(self.account_id.as_deref(), AccountProvider::Agy);
            self.host.record_limit(Observation {
                account_id: key,
                session_id: Some(self.session_id.clone()),
                source: if said { "agy:reply" } else { "agy:prompt" },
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
            self.rotation.keep_requests(&finished_msg, &steered);
            match self
                .try_rotate_after_limit(verdict, current_model.as_deref(), switches, Some(&finished_msg), allow_hold)
                .await
            {
                RotationAction::Switched => return TurnEndOutcome::Switched,
                RotationAction::Held => return TurnEndOutcome::Held,
                RotationAction::NotHandled => {}
            }
        }

        // When the child process is already dead (`!allow_pump`), drain
        // remaining queued messages before `notify_turn` so status
        // tracking observes `queued == 0`.
        let dropped = if allow_pump { Vec::new() } else { self.drain_queued_messages() };
        // A banner is in the transcript already, as what the turn said.
        let told = said || self.append_records(&[Record::Error { message: &error }.stamped()]).await;
        if let Some(qid) = unsent_qid {
            self.host.note_failed(Source::Agy, &self.session_id, qid, told);
        }
        if !allow_pump {
            let _ = self.append_dropped_queue_error(&dropped, &error).await;
        }
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.active = false;
            guard.preparing = false;
            let started_at = guard.turn_started_at.take().unwrap_or_else(|| finished_at.clone());
            guard.injection = Some(Injection::finished(started_at, finished_at, Some(error.clone()), was_interrupted));
        }
        self.host.poke_feed(Source::Agy, &self.session_id);
        self.notify_turn(InjectionRunState::Failed, Some(error), was_interrupted);
        if allow_pump && self.fatal.is_none() {
            Box::pin(self.pump()).await;
        }
        TurnEndOutcome::Finished
    }

    async fn finish_failed(&mut self, msg: &Message, error: &str) {
        let error = self.host.redact(error);
        let told = self.append_records(&[Record::Error { message: &error }.stamped()]).await;
        if !msg.is_continuation {
            self.host.note_failed(Source::Agy, &self.session_id, &msg.id, told);
        }
        let finished_at = iso8601(SystemTime::now());
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.active = false;
            guard.preparing = false;
            guard.turn_started_at = None;
            guard.injection = Some(Injection::finished(finished_at.clone(), finished_at, Some(error.clone()), false));
        }
        self.host.poke_feed(Source::Agy, &self.session_id);
        self.notify_turn(InjectionRunState::Failed, Some(error), false);
    }

    /// Force-terminate the child process after an unacknowledged cancel or
    /// second interrupt, draining remaining queued messages before publishing
    /// the final turn state and notification.
    async fn died(&mut self, reason: &str) {
        self.teardown_runtime().await;
        let tail = self.runtime.stderr.settled().await;
        let raw = if tail.is_empty() {
            reason.to_string()
        } else {
            format!("{reason}\n{tail}")
        };
        let message = self.host.redact(&raw);
        let flushed = self.translator.flush();
        if !flushed.is_empty() {
            self.append_records(&flushed).await;
        }
        self.end_steering().await;
        let finished = self.finish_turn();
        self.rotation.hold = None;
        self.set_holding(false);

        if let Some(Finished {
            interrupted: was_interrupted, ..
        }) = finished
        {
            // Drain queued messages first so `state.queued == 0` when
            // `notify_turn` fires; receipts are marked Failed after writing
            // the transcript errors below.
            let dropped = self.drain_queued_messages();
            self.append_records(&[Record::Error { message: &message }.stamped()]).await;
            let _ = self.append_dropped_queue_error(&dropped, &message).await;
            let finished_at = iso8601(SystemTime::now());
            {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.active = false;
                guard.preparing = false;
                let started_at = guard.turn_started_at.take().unwrap_or_else(|| finished_at.clone());
                guard.injection = Some(Injection::finished(started_at, finished_at, Some(message.clone()), was_interrupted));
            }
            self.host.poke_feed(Source::Agy, &self.session_id);
            self.notify_turn(InjectionRunState::Failed, Some(message), was_interrupted);
            self.cmds.close();
        } else {
            self.fail_remaining_queue(&message).await;
        }
    }

    /// The turn in flight is over: the message it ran, and whether it was
    /// asked to stop. The commands it waited on go with it, before the state
    /// that says it ended is published and before [`Driver::notify_turn`]:
    /// a turn-end alert, a status receipt or the idle check that read them
    /// would take a finished turn for one still minding work.
    fn finish_turn(&mut self) -> Option<Finished> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).commands.clear();
        self.turn.finish()
    }

    /// Keep `update` if it starts or ends a command the turn in flight waits
    /// on; whether what the session reports changed.
    fn note_command(&mut self, update: &droppen_acp::protocol::SessionUpdate) -> bool {
        if self.turn.in_flight.is_none() {
            return false;
        }
        self.state.lock().unwrap_or_else(|e| e.into_inner()).commands.note(update, Instant::now())
    }

    /// Report the commands whose wait ran out, once.
    fn show_waited_commands(&mut self) {
        let shown = self.state.lock().unwrap_or_else(|e| e.into_inner()).commands.show_due(Instant::now());
        if shown {
            self.host.poke_feed(Source::Agy, &self.session_id);
        }
    }

    fn apply_config_update(&mut self, update: &droppen_acp::protocol::SessionUpdate) -> bool {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let State { options, modes, .. } = &mut *guard;
        droppen_acp::options::apply_config_session_update(options, modes, update)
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
        self.pending_permissions
            .resolve_and_announce(&self.host, Source::Agy, &self.session_id, request_id, reply_action, by, |next| {
                state.lock().unwrap_or_else(|e| e.into_inner()).permission = next
            })
    }

    async fn cancel_all_permissions(&mut self) {
        let state = &self.state;
        self.pending_permissions
            .cancel_all_and_announce(&self.host, Source::Agy, &self.session_id, |next| {
                state.lock().unwrap_or_else(|e| e.into_inner()).permission = next
            });
    }

    async fn append_records(&mut self, records: &[Value]) -> bool {
        self.transcript.append(records).await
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

#[cfg(test)]
mod tests;
