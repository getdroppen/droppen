//! Command and shim output dispatch for [`super::Driver`].

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;

use droppen_base::procs;
use droppen_provider::common::{new_uuid, QueueOutcome};
use droppen_provider::{shim, InjectError, Sent};
use droppen_sessions::{InjectionRunState, Source};

use super::super::{write, Cmd, Request, Stop, ThreadArchiveParams, OVERSIZED_MESSAGE_ERROR, RPC_TIMEOUT};
use super::Driver;

impl Driver {
    pub(in crate::app_server) async fn command(&mut self, cmd: Cmd) -> Result<(), InjectError> {
        match cmd {
            Cmd::Archive(reply) => {
                if self.state.active.is_some() || !self.state.queue.is_empty() || !self.state.pending_permissions.is_empty() {
                    let _ = reply.send(Err(InjectError::message(
                        "Codex is running or has queued messages; stop it and clear the queue before archiving",
                    )));
                    return Ok(());
                }
                if self.state.archive_request.is_some() || self.link.at() < self.link.total() {
                    let _ = reply.send(Err(InjectError::message(
                        "Codex is awaiting archive confirmation or replaying session state; retry after it settles",
                    )));
                    return Ok(());
                }
                let id = format!("archive:{}", new_uuid());
                self.state.archive_request = Some(id.clone());
                self.archive_reply = Some(reply);
                self.archive_since = Instant::now();
                self.checkpoint();
                let request = Request {
                    id: &id,
                    method: "thread/archive",
                    params: ThreadArchiveParams {
                        thread_id: &self.record.session_id,
                    },
                };
                write(&mut self.link, &request).await?;
            }
            Cmd::Deliver(message, placement, reply) => {
                let id = message.id.clone();
                if self.state.archived || self.state.archive_request.is_some() {
                    let _ = reply.send(Err(InjectError::message("Codex session is archived or awaiting archive confirmation")));
                } else {
                    let queued = self.state.active.is_some() || !self.state.queue.is_empty();
                    // The head is the first message codex has not, and may not
                    // have: one whose start or steer is on its way is codex's,
                    // and one a dead process left unacknowledged may be.
                    let head = self
                        .state
                        .queue
                        .iter()
                        .position(|q| q.request.is_none() && !q.uncertain)
                        .unwrap_or(self.state.queue.len());
                    let at = placement.index(head, self.state.queue.len());
                    self.state.queue.insert(at, message);
                    if self.state.queue.iter().all(|q| q.request.is_none() && !q.uncertain) {
                        self.state.paused = false;
                    }
                    // The turn it lands behind, stopped in this same step, so
                    // that a turn ending meanwhile cannot hand the stop to the
                    // one this message starts.
                    let interrupted = placement.interrupt && self.turn_in_flight().is_some();
                    if interrupted {
                        self.state.interrupt_requested = true;
                    }
                    self.checkpoint();
                    let _ = reply.send(Ok(Sent {
                        queued,
                        position: queued.then_some(at + 1),
                        interrupted,
                    }));
                    if interrupted {
                        self.send_interrupt().await?;
                    }
                }
                // The message the start was for is in the queue, on view, or
                // refused: a Stop finds it there from now on, not by the start.
                let mut starting = self.starting.lock().unwrap_or_else(|e| e.into_inner());
                if starting.as_deref() == Some(id.as_str()) {
                    *starting = None;
                }
            }
            Cmd::Retire(reply) => {
                if self.state.active.is_some()
                    || !self.state.queue.is_empty()
                    || !self.state.pending_permissions.is_empty()
                    || self.state.archive_request.is_some()
                {
                    let _ = reply.send(Err(InjectError::message("a message is already running for this session")));
                    return Ok(());
                }
                // EOF is the polite end: codex finishes, writes nothing further
                // and exits. A link that will not take it is a process nobody
                // can replace safely, so the caller is told rather than raced.
                if tokio::time::timeout(RPC_TIMEOUT, self.link.close_stdin()).await.is_err() {
                    let _ = reply.send(Err(InjectError::message(
                        "the running Codex process did not accept the shutdown; try again",
                    )));
                    return Ok(());
                }
                // Waited out rather than assumed. A process that has not gone
                // when the budget runs out has *not* retired, and saying it has
                // is the worst answer available: the caller would immediately
                // start a second app-server on the same thread, under the new
                // key, beside one still holding the old key and the writer
                // lock. So nothing is torn down and nothing is handed over —
                // the run, the claim and the handle all stay exactly where they
                // are, and the send is refused. The EOF already sent still
                // stands, so the ordinary disconnect path cleans up when the
                // process does finally go.
                let deadline = Instant::now() + self.retire_wait;
                while procs::is_same_process(self.record.cli_pid, self.record.pid_token.as_deref()) && Instant::now() < deadline {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                if procs::is_same_process(self.record.cli_pid, self.record.pid_token.as_deref()) {
                    tracing::warn!(
                        session = %self.record.session_id,
                        pid = self.record.cli_pid,
                        "the Codex process did not exit after its stdin was closed; keeping the session on the account it is already running under"
                    );
                    let _ = reply.send(Err(InjectError::message(
                        "the running Codex process did not accept the shutdown; try again",
                    )));
                    return Ok(());
                }
                self.retiring = true;
                self.runs.host.journal.remove(&self.record.run_id);
                self.runs.host.withdraw_run(Source::Codex, &self.record.session_id);
                self.mcp.clear();
                self.runs.remove_mcp_config(self.record.shim.as_deref());
                // Only its own entry: the send that retires it has put the
                // session's next app server, still starting, in its place.
                {
                    let mut servers = self.runs.codex_servers.lock().unwrap_or_else(|e| e.into_inner());
                    if servers
                        .get(&self.record.session_id)
                        .is_some_and(|handle| Arc::ptr_eq(&handle.shared, &self.shared))
                    {
                        servers.remove(&self.record.session_id);
                    }
                }
                // Released before the reply, because the caller's very next move
                // is to claim this session for the process it is about to start.
                self.lease.release();
                #[cfg(test)]
                self.runs.host.step("codex retired", Source::Codex, Some(&self.record.session_id));
                let _ = reply.send(Ok(()));
            }
            Cmd::Interrupt(stop) => {
                // A Stop stops the turn it names and no other. One for a
                // message that waits to start by itself is kept for that
                // message's own start, whatever runs before it: the turn a
                // resume reports in progress, say, or messages the process
                // before this one left queued. Anything else names a turn that
                // is over, or a message that will not start by itself (the
                // queue paused behind one the process before this one left
                // unanswered, say), and is dropped. Kept, `interrupt_requested`
                // would stop whichever turn the user starts next, however much
                // later, and a restart would read it back from the journal.
                // The route has answered already that the Stop was taken: one
                // is taken while the app server starts ([`Handle::interrupt`]),
                // before anybody can tell whether the queue will be paused.
                // The message it was sent for waits in the paused queue.
                if !self.stops_running(&stop) {
                    if let Stop::Message(message) = &stop {
                        if self.waits_to_start(message) {
                            self.stop_next = Some(message.clone());
                        }
                    }
                    return Ok(());
                }
                self.state.interrupt_requested = true;
                self.checkpoint();
                self.send_interrupt().await?;
            }
            Cmd::Queue { id, steer, reply } => {
                let Some(index) = self.state.queue.iter().position(|q| q.id == id) else {
                    let _ = reply.send(QueueOutcome::Unknown);
                    return Ok(());
                };
                if self.state.queue[index].request.is_some() {
                    let _ = reply.send(QueueOutcome::AlreadySteered);
                    return Ok(());
                }
                if !steer {
                    let dropped = self.state.queue.remove(index);
                    self.checkpoint();
                    self.runs.host.note_receipt(
                        Source::Codex,
                        &self.record.session_id,
                        &dropped.id,
                        droppen_sessions::delivery::ReceiptStatus::Failed,
                    );
                    let _ = reply.send(QueueOutcome::Done);
                } else {
                    if self.state.queue[index].uncertain {
                        let _ = reply.send(QueueOutcome::Refused { reason: "delivery was not acknowledged before Codex exited; inspect the transcript, then remove this queued entry before resending".into() });
                        return Ok(());
                    }
                    let busy = self.state.active.is_some();
                    if busy
                        && (["model", "effort"].iter().any(|key| {
                            self.state.queue[index]
                                .params
                                .get(*key)
                                .is_some_and(|wanted| self.state.settings.get(*key) != Some(wanted))
                        }) || self.steer_permission_mismatch(&self.state.queue[index]))
                    {
                        let _ = reply.send(QueueOutcome::Refused {
                            reason: "Codex steer keeps the active turn's model, effort and permissions; wait for the next turn to change them".into(),
                        });
                        return Ok(());
                    }
                    if !busy && self.state.queue.iter().any(|q| q.request.is_some()) {
                        let _ = reply.send(QueueOutcome::Unreachable);
                        return Ok(());
                    }
                    if !busy {
                        if let Err(error) = self.maybe_respawn_for_mcp().await {
                            let _ = reply.send(QueueOutcome::Refused { reason: error.to_string() });
                            return Ok(());
                        }
                    }
                    self.state.paused = false;
                    self.replies.insert(id, reply);
                    self.submit(index, busy).await?;
                }
            }
            Cmd::RefreshMcp => self.on_refresh_mcp(),
            Cmd::PermissionPicked(permission) => self.on_permission_picked(permission),
            Cmd::RespondPermission {
                request_id,
                reply,
                by,
                respond,
            } => {
                self.handle_respond_permission(&request_id, reply, by, respond).await;
            }
        }
        Ok(())
    }

    pub(in crate::app_server) async fn output(&mut self, output: shim::Output) -> Result<(), InjectError> {
        if self.link.at() <= self.state.cursor {
            return Ok(());
        }
        let line = match output {
            shim::Output::Line(line) => line,
            shim::Output::Gap { .. } => {
                return Err(InjectError::message("Codex replay buffer overflowed; refusing to guess delivery state"));
            }
            shim::Output::Oversized { bytes, has_rpc_id: true } => {
                tracing::warn!(
                    session = %self.record.session_id,
                    bytes,
                    "Codex stdout RPC message exceeded line limit"
                );
                return Err(InjectError::message(OVERSIZED_MESSAGE_ERROR));
            }
            shim::Output::Oversized { bytes, has_rpc_id: false } => {
                tracing::warn!(
                    session = %self.record.session_id,
                    bytes,
                    "Codex skipped oversized notification exceeding line limit"
                );
                return Ok(());
            }
        };
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            return Ok(());
        };
        if value.get("method").is_some() && value.get("id").is_some() {
            return self.handle_server_request(&value).await;
        }
        if self.state.archive_request.is_some() && self.state.archive_request.as_deref() == value["id"].as_str() {
            self.state.archive_request = None;
            let result = if let Some(error) = value.get("error") {
                self.checkpoint();
                Err(InjectError::message(self.runs.host.redact(&error.to_string())))
            } else {
                self.state.archived = true;
                self.state.injection = None;
                self.checkpoint();
                self.close_archived().await;
                Ok(())
            };
            if let Some(reply) = self.archive_reply.take() {
                let _ = reply.send(result);
            }
            return Ok(());
        }
        if let Some(index) = self
            .state
            .queue
            .iter()
            .position(|q| q.request.as_deref() == value["id"].as_str() && q.request.is_some())
        {
            let Some(request) = self.state.queue[index].request.take() else {
                return Ok(());
            };
            let inflight = self
                .inflight_turn_permission
                .take()
                .filter(|override_perm| override_perm.request_id == request);
            let qid = self.state.queue[index].id.clone();
            let outcome = if let Some(error) = value.get("error") {
                if self.maybe_downgrade_granular_turn(index, &request, error).await? {
                    return Ok(());
                }
                self.state.paused = true;
                if request.starts_with("start:") {
                    self.state.interrupt_requested = false;
                    self.interrupt = None;
                    let reported = self.runs.host.redact(&error.to_string());
                    self.finish(Some(reported), false);
                }
                QueueOutcome::Refused {
                    reason: self.runs.host.redact(&error.to_string()),
                }
            } else {
                let sent = self.state.queue.remove(index);
                // Acknowledged: a turn started with it, or it was steered into
                // the one running. Either way codex has it.
                self.runs.host.note_receipt(
                    Source::Codex,
                    &self.record.session_id,
                    &sent.id,
                    droppen_sessions::delivery::ReceiptStatus::Sent,
                );
                if request.starts_with("start:") {
                    if let Some(turn) = value["result"]["turn"]["id"].as_str() {
                        // A response may follow turn/completed; do not resurrect it.
                        if self.state.completed_turn.as_deref() != Some(turn) {
                            self.state.active = Some(turn.into());
                            self.state.active_message = Some(qid.clone());
                            if !self.state.injection.as_ref().is_some_and(|i| i.state == InjectionRunState::Running) {
                                self.running();
                            }
                        }
                    }
                    let mut sent_params = sent.params;
                    let mut asked_permission = sent.permission;
                    if let Some(override_perm) = inflight {
                        if let Some(map) = sent_params.as_object_mut() {
                            map.insert("sandboxPolicy".to_string(), override_perm.sandbox_policy);
                        }
                        asked_permission = Some(override_perm.permission);
                    }
                    super::super::driver_io::apply_turn_ack_settings(&mut self.state, &sent_params, self.record.payload.chat == Some(true));
                    self.name_running_policy(asked_permission);
                }
                QueueOutcome::Done
            };
            self.checkpoint();
            if let Some(reply) = self.replies.remove(&qid) {
                let _ = reply.send(outcome);
            }
        }
        // Ahead of the thread filter, which it would not pass: the update is
        // about the *account*, carries no `threadId`, and this process is that
        // account's for its whole life. Recorded, and otherwise ignored exactly
        // as it always was.
        if value["method"] == "account/rateLimits/updated" {
            self.note_rate_limits(&value["params"]);
            return Ok(());
        }
        if value["params"]["threadId"] != self.record.session_id {
            return Ok(());
        }
        match value["method"].as_str() {
            Some("turn/started") => {
                self.state.active = value["params"]["turn"]["id"].as_str().map(str::to_owned);
                if !self.state.injection.as_ref().is_some_and(|i| i.state == InjectionRunState::Running) {
                    self.running();
                }
                self.checkpoint();
                self.send_interrupt().await?;
            }
            Some("item/started") => self.on_item_started(&value["params"]),
            Some("item/completed") => self.on_item_completed(&value["params"]),
            Some("serverRequest/resolved") => self.on_server_request_resolved(&value["params"]),
            Some("turn/completed") => {
                let turn = &value["params"]["turn"];
                if self.state.active.as_deref().is_none_or(|active| Some(active) == turn["id"].as_str()) {
                    self.cancel_pending_permissions(turn["id"].as_str());
                    self.state.active = None;
                    self.state.active_message = None;
                    self.state.completed_turn = turn["id"].as_str().map(str::to_owned);
                    self.state.interrupt_requested = false;
                    self.interrupt = None;
                    let interrupted = turn["status"] == "interrupted";
                    let failed = turn["status"] == "failed";
                    self.state.paused |= failed;
                    self.finish(
                        if failed {
                            Some(self.runs.host.redact(&turn["error"].to_string()))
                        } else {
                            None
                        },
                        interrupted,
                    );
                    self.checkpoint();
                    if failed {
                        self.note_turn_error(&turn["error"]);
                    } else if turn["status"] == "completed" {
                        self.note_turn_completed();
                    }
                    if self.link.at() > self.link.total() {
                        if let (Some(injection), Some(alerts)) = (&self.state.injection, self.runs.host.alerts.get()) {
                            alerts.turn(
                                self.runs.host.paths.clone(),
                                Source::Codex,
                                self.record.session_id.clone(),
                                injection.state,
                                injection.error.0.clone(),
                                injection.interrupted,
                                self.runs.host.driver_states_of(&*self.runs),
                            );
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}
