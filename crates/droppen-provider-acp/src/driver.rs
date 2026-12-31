//! One ACP session's driver: its queue, its turns, its transcript, and the
//! agent process behind them.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use tokio::sync::mpsc;

use crate::agents::AcpAgent;
use crate::sessions::{Record, Translator};
use droppen_acp::client::{Client, IncomingPermission};
use droppen_acp::conn::{Conn, Event};
use droppen_acp::permissions::PermissionQueue;
use droppen_acp::runtime::{build_prompt_blocks, Process, StderrTail, Transcript};
use droppen_base::time::iso8601;
use droppen_provider::{InjectError, PermissionOutcome, PermissionReply, QueueOutcome, Sent};
use droppen_sessions::{Injection, InjectionRunState, Source};

mod config;
mod handle;
mod idle;
mod mcp;

use config::Unset;
pub(crate) use handle::{Cmd, Handle};
pub(super) use handle::{Delivery, Message, State};

pub(super) struct Driver {
    pub(super) runs: Arc<super::AcpRuns>,
    /// The agent the session runs on, as it was configured when this process
    /// started.
    pub(super) agent: AcpAgent,
    /// This server's id for the session: what the feed, the receipts and the
    /// session row know it by.
    pub(super) id: String,
    /// The agent's id for it: what every request to the agent names, and what
    /// its notifications carry.
    pub(super) agent_session: String,
    pub(super) process: Process,
    pub(super) conn: Conn,
    pub(super) client: Arc<Client>,
    pub(super) stderr: StderrTail,
    pub(super) transcript: Transcript,
    pub(super) translator: Translator,
    pub(super) state: State,
    pub(super) shared: Arc<Mutex<State>>,
    pub(super) rx: mpsc::UnboundedReceiver<Cmd>,
    /// Incoming `session/request_permission` requests from the ACP client task.
    pub(super) perm_rx: mpsc::UnboundedReceiver<IncomingPermission>,
    /// Permission prompts this session is currently blocked on, oldest first.
    pub(super) pending_permissions: PermissionQueue,
    /// Its handle's count of messages on their way ([`Handle::deliver`]).
    pub(super) in_flight: Arc<AtomicUsize>,
    /// Its handle's [`Handle::retire`].
    pub(super) retire: Arc<AtomicBool>,
    /// A cancel was sent for the turn in flight.
    pub(super) interrupted: bool,
    /// When the cancel was sent, for escalating to process termination if the
    /// agent ignores `session/cancel`.
    pub(super) interrupt_since: Option<Instant>,
    /// The model, effort and permission mode the transcript last recorded the
    /// session running on, so a `config` record is written only when they change.
    pub(super) recorded_choice: Option<(Option<String>, Option<String>, Option<String>)>,
    /// Where the session runs: checked for workspace `.mcp.json` on idle exit.
    pub(super) workdir: PathBuf,
    /// Shared idle-retirement child-guard state (async guard re-arm, startup
    /// children, ceiling timer, and semaphore retry backoff).
    pub(super) idle_guard: droppen_provider::idle_exit::IdleChildGuard,
    /// What keeps the tokens this process's extra MCP servers were given
    /// good; dropped with the process, which ends them.
    pub(super) mcp_lease: Option<Arc<dyn droppen_provider::McpLease>>,
    /// Its handle's [`Handle::refresh_mcp`].
    pub(super) mcp_refresh: Arc<AtomicBool>,
    /// Queue id of the cold-start message persisted before `session/load`,
    /// cleared once received via `Cmd::Deliver`.
    pub(super) cold_qid: Option<String>,
}

impl Driver {
    fn publish(&mut self) {
        *self.shared.lock().unwrap_or_else(|e| e.into_inner()) = self.state.clone();
        self.runs.host.poke_feed(Source::Acp, &self.id);
    }

    /// Nothing to do: no turn, no queue, no message on its way, and no pending permission.
    fn idle(&self) -> bool {
        !self.state.active && self.state.queue.is_empty() && self.in_flight.load(Ordering::Acquire) == 0 && self.pending_permissions.is_empty()
    }

    /// Atomically notify status tracking (`Alerts::retired`), remove this
    /// driver's handle from `acp_servers`, and close its inbox ONLY if nothing
    /// is in flight, queued, or waiting on permission/agent events (L4 + L5).
    /// Returns `false` if a concurrent send, permission prompt, or agent event
    /// arrived first.
    fn leave_if_idle(&mut self) -> bool {
        let key = self.runs.host.key_of(Source::Acp, &self.id);
        // Step 1: Under `acp_servers` lock, verify idle/empty, mark handle
        // retiring (so `visible()`/`has_resident()` stays true until step 3),
        // and close `rx`. Never invoke `alerts.retired` while holding
        // `acp_servers` to avoid lock-order inversion with `agent_status.tracker()` (N1).
        let claimed = {
            let servers = self.runs.acp_servers.lock().unwrap_or_else(|e| e.into_inner());
            if !self.idle() || !self.rx.is_empty() || !self.perm_rx.is_empty() || !self.conn.events.is_empty() {
                false
            } else {
                if let Some(handle) = servers.get(&key).filter(|h| h.shares(&self.shared)) {
                    handle.leaving.store(true, Ordering::Release);
                    handle.retire();
                }
                self.rx.close();
                true
            }
        };
        if !claimed {
            return false;
        }
        // Step 2: Notify status tracking with ZERO provider locks held (N1 + L5).
        if let Some(alerts) = self.runs.host.alerts.get() {
            alerts.retired(Source::Acp, &self.id);
        }
        // Step 3: Clear `leaving` and remove our handle from `acp_servers` if
        // no concurrent send has already replaced it with a fresh process.
        let mut servers = self.runs.acp_servers.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(handle) = servers.get(&key).filter(|handle| handle.shares(&self.shared)) {
            handle.leaving.store(false, Ordering::Release);
            servers.remove(&key);
        }
        true
    }

    pub(super) async fn run(mut self) {
        let mut idle_since = Instant::now();
        let mut policy_rx = droppen_provider::idle_exit::subscribe();
        loop {
            if self.idle() && self.retire.load(Ordering::Acquire) {
                // The handle stays, closed, so the session row still says how
                // the last turn ended; the next message starts a new process.
                self.exit().await;
                return;
            }
            // New extra MCP servers, or new tokens for them ([`Driver::renew_mcp`]).
            if !self.renew_mcp(&mut idle_since).await {
                return;
            }
            while !self.state.active {
                let Some(message) = self.state.queue.pop_front() else {
                    break;
                };
                self.runs.host.pending().mark_taken(&message.id);
                // Off the queue and not yet a turn: published as starting,
                // so the session is not idle while the message's model or
                // effort is set, and a Stop is for the turn it starts.
                self.state.preparing = true;
                self.idle_guard.on_busy();
                self.publish();
                if let Err(error) = self.submit(message).await {
                    self.died(&error.to_string()).await;
                    return;
                }
                idle_since = Instant::now();
            }
            let idle_deadline = self.next_idle_deadline(idle_since);
            let interrupt_deadline = self.interrupt_since.map(|at| at + self.runs.host.interrupt_step);
            let commands_due = self.state.commands.due();
            let mut reset_idle = true;
            tokio::select! {
                event = self.conn.events.recv() => match event {
                    Some(Event::Update(notification)) => {
                        if notification.session_id == self.agent_session {
                            let State { options, modes, .. } = &mut self.state;
                            if droppen_acp::options::apply_config_session_update(options, modes, &notification.update) {
                                self.publish();
                            }
                            let records = self.translator.update(&notification.update);
                            if !records.is_empty() {
                                self.transcript.append(&records).await;
                                self.runs.host.poke_feed(Source::Acp, &self.id);
                            }
                            if self.state.active && self.state.commands.note(&notification.update, Instant::now()) {
                                self.publish();
                            }
                        }
                    }
                    Some(Event::Prompted(result)) => self.prompted(result).await,
                    Some(Event::Closed) | None => {
                        self.died(&format!("{} exited", self.agent.name)).await;
                        return;
                    }
                },
                Some(incoming) = self.perm_rx.recv() => {
                    self.open_permission(incoming);
                }
                cmd = self.rx.recv() => match cmd {
                    Some(Cmd::Stop(reply)) => {
                        let idle = self.idle();
                        if idle {
                            self.exit().await;
                        }
                        let _ = reply.send(idle);
                        if idle {
                            return;
                        }
                    }
                    Some(cmd) => {
                        if let Err(error) = self.command(cmd).await {
                            self.died(&error.to_string()).await;
                            return;
                        }
                    }
                    None => {
                        self.exit().await;
                        return;
                    }
                },
                Ok(()) = policy_rx.changed() => {
                    // Settings or pin state changed; recompute deadline on next
                    // iteration without resetting `idle_since`.
                    reset_idle = false;
                }
                _ = async {
                    if let Some(deadline) = idle_deadline {
                        tokio::time::sleep_until(deadline).await;
                    }
                }, if idle_deadline.is_some() => {
                    if self.try_idle_exit(&mut idle_since).await {
                        return;
                    }
                    reset_idle = false;
                }
                _ = async {
                    if let Some(deadline) = interrupt_deadline {
                        tokio::time::sleep_until(deadline.into()).await;
                    }
                }, if self.state.active && interrupt_deadline.is_some() => {
                    self.died(&format!("{} did not stop after cancel; terminated", self.agent.name)).await;
                    return;
                }
                _ = async {
                    if let Some(due) = commands_due {
                        tokio::time::sleep_until(due.into()).await;
                    }
                }, if commands_due.is_some() => {
                    if self.state.commands.show_due(Instant::now()) {
                        self.publish();
                    }
                    reset_idle = false;
                }
            }
            if reset_idle {
                idle_since = Instant::now();
            }
        }
    }

    async fn command(&mut self, cmd: Cmd) -> Result<(), InjectError> {
        match cmd {
            Cmd::Deliver(message, placement, reply, counted) => {
                if self.cold_qid.as_deref() == Some(message.id.as_str()) {
                    self.cold_qid = None;
                }
                self.runs.host.pending().record(&message.id, Source::Acp, &self.id, &message.text);
                let queued = self.state.active || !self.state.queue.is_empty();
                // The queue holds only what waits: the message a turn runs is
                // off it, so its head is the next message taken.
                let at = placement.index(0, self.state.queue.len());
                self.state.queue.insert(at, message);
                // The turn it lands behind, and in this same step, so that a
                // turn ending meanwhile cannot hand the stop to this message's
                // own. One already being cancelled is left to that cancel.
                let interrupted = placement.interrupt && self.state.active;
                self.publish();
                // In the queue now, where the session's row and its busyness see it.
                drop(counted);
                let _ = reply.send(Sent {
                    queued,
                    position: queued.then_some(at + 1),
                    interrupted,
                });
                if interrupted && !self.interrupted {
                    self.cancel_turn().await?;
                }
            }
            Cmd::Interrupt(turn) => {
                if self.state.active && self.state.turns == turn {
                    if !self.interrupted {
                        self.cancel_turn().await?;
                    } else {
                        // A second Stop while already cancelling escalates immediately
                        // to process termination via `died()`.
                        return Err(InjectError::message(format!("{} stopped by force", self.agent.name)));
                    }
                }
            }
            Cmd::RespondPermission {
                request_id,
                reply,
                by,
                respond,
            } => {
                let outcome = self.respond_permission(&request_id, reply, by);
                let _ = respond.send(outcome);
            }
            Cmd::Queue { id, steer, reply } => {
                let Some(index) = self.state.queue.iter().position(|message| message.id == id) else {
                    let _ = reply.send(QueueOutcome::Unknown);
                    return Ok(());
                };
                if steer {
                    let _ = reply.send(QueueOutcome::Refused {
                        reason: format!("{} takes the next message when the turn in flight ends", self.agent.name),
                    });
                    return Ok(());
                }
                let dropped = self.state.queue.remove(index).expect("an index the queue just gave");
                self.publish();
                self.runs
                    .host
                    .note_receipt(Source::Acp, &self.id, &dropped.id, droppen_sessions::delivery::ReceiptStatus::Failed);
                let _ = reply.send(QueueOutcome::Done);
            }
            // Acted on at the top of the loop.
            Cmd::Woken => {}
            Cmd::Stop(_) => unreachable!("handled by the loop"),
        }
        Ok(())
    }

    /// Ask the agent to end the turn in flight, and start the clock on it.
    async fn cancel_turn(&mut self) -> Result<(), InjectError> {
        self.interrupted = true;
        self.interrupt_since = Some(Instant::now());
        // ACP requires cancelling all pending permission requests when
        // sending session/cancel so the agent unblocks promptly.
        self.cancel_permissions();
        self.conn.cancel(&self.agent_session).await
    }

    async fn submit(&mut self, message: Message) -> Result<(), InjectError> {
        if self.idle_guard.needs_startup_capture() {
            let captured = match self.process.pid() {
                Some(pid) => droppen_provider::children::capture_startup_children(&self.runs.process_cache, pid).await,
                None => None,
            };
            self.idle_guard.record_startup_children(captured);
        }
        self.transcript
            .append(&[Record::User {
                text: &message.text,
                images: &message.images,
                files: &message.files,
            }
            .stamped()])
            .await;
        if let Err(unset) = self.configure(&message).await {
            // The turn never starts: the session would have run on a model or
            // at an effort nobody asked for.
            self.runs
                .host
                .note_receipt(Source::Acp, &self.id, &message.id, droppen_sessions::delivery::ReceiptStatus::Failed);
            return match unset {
                Unset::Refused(reason) => {
                    let said = self.redact(&reason);
                    self.transcript.append(&[Record::Error { message: &said }.stamped()]).await;
                    self.start_turn();
                    self.end_turn(Some(said), false);
                    Ok(())
                }
                // Said once, by `died`, which this ends in: the turn it ends
                // with the end of the agent's stderr, and the queue behind it.
                Unset::Silent(reason) => {
                    self.start_turn();
                    Err(InjectError::message(reason))
                }
            };
        }
        self.record_choice().await;
        let caps = self.conn.prompt_capabilities();
        let content = match build_prompt_blocks(&self.runs.host.paths, &message.text, &message.images, &message.files, &caps).await {
            Ok(content) => content,
            Err(reason) => {
                self.runs
                    .host
                    .note_receipt(Source::Acp, &self.id, &message.id, droppen_sessions::delivery::ReceiptStatus::Failed);
                let said = self.redact(&reason);
                self.transcript.append(&[Record::Error { message: &said }.stamped()]).await;
                self.start_turn();
                self.end_turn(Some(said), false);
                return Ok(());
            }
        };
        if let Err(error) = self.conn.prompt(&self.agent_session, content).await {
            // The prompt did not reach the agent, so the turn never started:
            // the message failed, and `died`, which this ends in, says so
            // once, as for a switch it never answered.
            self.runs
                .host
                .note_receipt(Source::Acp, &self.id, &message.id, droppen_sessions::delivery::ReceiptStatus::Failed);
            self.start_turn();
            return Err(error);
        }
        self.runs
            .host
            .note_receipt(Source::Acp, &self.id, &message.id, droppen_sessions::delivery::ReceiptStatus::Sent);
        self.start_turn();
        Ok(())
    }

    /// Mark a turn as started, on the row and in the mirror.
    fn start_turn(&mut self) {
        let now = iso8601(SystemTime::now());
        self.interrupted = false;
        self.state.active = true;
        self.state.preparing = false;
        self.state.turns += 1;
        self.state.turn_started_at = Some(now.clone());
        self.state.injection = Some(Injection {
            state: InjectionRunState::Running,
            error: droppen_http::openapi_ext::Nullable(None),
            interrupted: false,
            started_at: now,
            finished_at: droppen_http::openapi_ext::Nullable(None),
        });
        self.publish();
    }

    /// The turn in flight ended: say how, in the transcript and on the row.
    async fn prompted(&mut self, result: Result<crate::protocol::PromptResponse, String>) {
        if !self.state.active {
            return;
        }
        let mut records = self.translator.flush();
        let (error, cancelled) = match result {
            Ok(response) => {
                let stop = response.stop_reason.as_str();
                records.push(Record::TurnEnd { stop_reason: stop }.stamped());
                (None, stop == "cancelled")
            }
            Err(error) => {
                let message = self.redact(&error);
                records.push(Record::Error { message: &message }.stamped());
                (Some(message), false)
            }
        };
        self.transcript.append(&records).await;
        let interrupted = cancelled || (self.interrupted && error.is_some());
        self.end_turn(error, interrupted);
    }

    fn end_turn(&mut self, error: Option<String>, interrupted: bool) {
        // The commands the turn waited on go with it, before the state that
        // says it ended is published and before the alert: a turn-end alert,
        // a status receipt or the idle check that read them would take a
        // finished turn for one still minding work.
        self.state.commands.clear();
        self.cancel_permissions();
        self.interrupted = false;
        self.interrupt_since = None;
        self.state.active = false;
        self.state.turn_started_at = None;
        let started_at = self
            .state
            .injection
            .as_ref()
            .map(|injection| injection.started_at.clone())
            .unwrap_or_else(|| iso8601(SystemTime::now()));
        let outcome = if error.is_some() || interrupted {
            InjectionRunState::Failed
        } else {
            InjectionRunState::Ok
        };
        self.state.injection = Some(Injection {
            state: outcome,
            error: droppen_http::openapi_ext::Nullable(error.clone()),
            interrupted,
            started_at,
            finished_at: droppen_http::openapi_ext::Nullable(Some(iso8601(SystemTime::now()))),
        });
        self.publish();
        if let Some(alerts) = self.runs.host.alerts.get() {
            alerts.turn(
                self.runs.host.paths.clone(),
                Source::Acp,
                self.id.clone(),
                outcome,
                error,
                interrupted,
                self.runs.host.driver_states_of(&*self.runs),
            );
        }
    }

    /// What the agent said, fit to be stored and shown.
    fn redact(&self, text: &str) -> String {
        self.runs.redact_acp(&self.agent, text)
    }

    /// The process went away, or stopped answering: say so, and fail what
    /// was waiting for it.
    async fn died(&mut self, reason: &str) {
        // What the process ran ends with it.
        self.state.commands.clear();
        self.cancel_permissions();
        self.client.kill_all();
        self.process.kill().await;
        let tail = self.stderr.settled().await;
        let message = self.redact(&if tail.is_empty() {
            reason.to_string()
        } else {
            format!("{reason}\n{tail}")
        });
        tracing::warn!(session = %self.id, agent = %self.agent.id, error = %message, "the agent process for this session is gone");
        let mut records = self.translator.flush();
        if self.state.active || !self.state.queue.is_empty() {
            records.push(Record::Error { message: &message }.stamped());
        }
        self.transcript.append(&records).await;
        for qid in std::mem::take(&mut self.state.queue).into_iter().map(|m| m.id).chain(self.cold_qid.take()) {
            self.runs
                .host
                .note_receipt(Source::Acp, &self.id, &qid, droppen_sessions::delivery::ReceiptStatus::Failed);
        }
        if self.state.active {
            let interrupted = self.interrupted;
            self.end_turn(Some(message), interrupted);
        } else {
            self.publish();
        }
        // The handle stays in the map with its sender closed, so the session
        // row still says how the last turn ended; the next message replaces it.
        self.rx.close();
    }

    /// End the process politely: an ACP agent over stdio exits when its input
    /// closes.
    async fn exit(&mut self) {
        self.cancel_permissions();
        self.rx.close();
        self.client.kill_all();
        self.conn.close().await;
        self.process.end(Duration::from_secs(10)).await;
    }

    fn open_permission(&mut self, incoming: IncomingPermission) {
        let env = self.agent.env.clone();
        let runs = self.runs.clone();
        let state = &mut self.state;
        let shared = &self.shared;
        self.pending_permissions.open_and_announce(
            &self.runs.host,
            Source::Acp,
            &self.id,
            incoming,
            move |s| {
                let redacted = runs.host.redact(s);
                droppen_base::process_env::redact_values(&redacted, env.iter().map(|v| v.value.as_str()))
            },
            |next| {
                state.permission = next;
                *shared.lock().unwrap_or_else(|e| e.into_inner()) = state.clone();
            },
        );
    }

    fn respond_permission(&mut self, request_id: &str, reply: PermissionReply, by: Option<String>) -> PermissionOutcome {
        let state = &mut self.state;
        let shared = &self.shared;
        self.pending_permissions
            .resolve_and_announce(&self.runs.host, Source::Acp, &self.id, request_id, reply, by, |next| {
                state.permission = next;
                *shared.lock().unwrap_or_else(|e| e.into_inner()) = state.clone();
            })
    }

    fn cancel_permissions(&mut self) {
        let state = &mut self.state;
        let shared = &self.shared;
        self.pending_permissions
            .cancel_all_and_announce(&self.runs.host, Source::Acp, &self.id, |next| {
                state.permission = next;
                *shared.lock().unwrap_or_else(|e| e.into_inner()) = state.clone();
            });
    }
}

pub(super) use droppen_acp::options::current_mode;

#[cfg(test)]
mod tests;
