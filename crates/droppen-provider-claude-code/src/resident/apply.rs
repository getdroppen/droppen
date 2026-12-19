//! "Apply now": a session's settings taken by its live process on request,
//! rather than with the next message, for [`Driver`] and [`ClaudeCodeRuns`].
//!
//! A claude process takes its model, effort and permission mode on its command
//! line, so a changed setting reaches a running session only through a new
//! process — which the next message brings, or waits for while the process
//! minds background work. This is the way to have it now, and it has exactly
//! two moves: restart for the message parked waiting for the change, or retire
//! the process so the next message starts one. Restarting an idle process with
//! no message for it is not one of them: claude says nothing, `init` included,
//! until it has read a first message, so a process started for nothing would
//! sit in `Starting` until somebody sent one.

use super::*;
use droppen_provider::ApplyOutcome;

impl Driver {
    /// Apply the session's settings to its process now, answering `reply`
    /// once that is done or refused.
    ///
    /// * a message **parked** for new settings behind background work goes to
    ///   a process started for it, as the steer button does
    ///   ([`Driver::restart_for_steer`]);
    /// * an **idle** process with nothing queued is retired
    ///   ([`RetireReason::ApplySettings`]), and the next message starts one
    ///   under the settings it carries;
    /// * anything **in flight** — a turn, a prompt waiting for an answer, a
    ///   steered message, a queue held after a limit, a process still starting
    ///   or reading back its history — is refused in words for the user: a
    ///   process is only ever replaced from idle.
    ///
    /// Either move ends whatever the process was minding in the background and
    /// its session-only scheduled tasks; asking the user first is the client's
    /// part, from `background` and `scheduled` on the row.
    pub(super) async fn apply_settings(&mut self, reply: tokio::sync::oneshot::Sender<ApplyOutcome>) {
        if self.retiring {
            self.join_retirement(reply);
            return;
        }
        if let Some(why) = self.apply_refusal() {
            let _ = reply.send(ApplyOutcome::Refused(why.to_string()));
            return;
        }
        if self.awaiting_background && !self.queue.is_empty() {
            let outcome = self.restart_parked_head().await;
            let _ = reply.send(outcome);
            return;
        }
        if !self.queue.is_empty() {
            // Not reachable from idle with no park and no hold: the pump has
            // already taken the head. Refused rather than retired, because a
            // retirement with a queue would fail the queue.
            let _ = reply.send(ApplyOutcome::Refused(
                "a message is about to start, and it carries its own settings".to_string(),
            ));
            return;
        }
        self.retire_for_settings(reply).await;
    }

    /// Why the process cannot be replaced now, or `None` when it can.
    fn apply_refusal(&self) -> Option<&'static str> {
        if self.replaying {
            return Some("the session is still reading back its history after a restart; try again in a moment");
        }
        if self.awaiting_user() {
            return Some("the session is waiting for an answer to a question or a permission prompt; answer it first");
        }
        if self.turn.is_some() || !self.ready {
            return Some("a turn is running; the new settings apply once it ends, or stop it first");
        }
        if !self.delivered_ahead.is_empty() {
            return Some("a steered message is already in the process' input and runs next; apply once it has run");
        }
        if self.hold.is_some() {
            return Some("the queue is held after a usage limit; the new settings apply when it moves");
        }
        None
    }

    /// Restart for the message at the head of a parked queue.
    ///
    /// From idle the restart has one way to be refused: a head with no recipe
    /// ([`Pending::recipe`]), one a journal kept across a server restart
    /// without the environment a process needs. It is refused, and the process
    /// is not retired instead: retiring a process with a queue fails the queue,
    /// and the user would lose a message for having asked for a restart. Not
    /// reachable through a restart as things stand — an attach drops a message
    /// the running process cannot take ([`inherited_queue`]) and the pump fails
    /// a recipe-less head before it can park — so this is the answer should
    /// that change, not a path anyone takes today.
    async fn restart_parked_head(&mut self) -> ApplyOutcome {
        match self.restart_for_steer(0).await {
            QueueOutcome::Done => ApplyOutcome::Restarted,
            QueueOutcome::NeedsRestart { differences } => ApplyOutcome::Refused(format!(
                "the waiting message needs {differences}, and what is needed to start a process for it did not survive \
                 the server restart; delete it and send it again"
            )),
            QueueOutcome::Unreachable => {
                ApplyOutcome::Refused("the new process could not be started; the session is ending, and its message with it".to_string())
            }
            // Answers a restart for the head never gives: logged, and refused
            // in words, should that change.
            outcome @ (QueueOutcome::Refused { .. } | QueueOutcome::NoResident | QueueOutcome::Unknown | QueueOutcome::AlreadySteered) => {
                tracing::warn!(session = %self.id, ?outcome, "restarting for the parked message gave an answer apply does not expect");
                ApplyOutcome::Refused("the waiting message could not be restarted for; try again, or delete it and send it again".to_string())
            }
        }
    }

    /// Retire the idle process and answer `reply` once it has exited.
    async fn retire_for_settings(&mut self, reply: tokio::sync::oneshot::Sender<ApplyOutcome>) {
        let now = Instant::now();
        self.scheduled.prune_expired(now);
        tracing::info!(
            session = %self.id,
            tasks = self.background.len(),
            scheduled = %self.scheduled.active_descriptions(now).join(", "),
            "retiring claude so the session's next message starts it under the settings it carries"
        );
        self.join_retirement(reply);
        self.begin_retire(RetireReason::ApplySettings).await;
    }

    /// Answer `reply` when the retirement under way, or about to start, is
    /// over: the process has exited, or it will not.
    ///
    /// An idle retirement joined here becomes one applying settings, and is
    /// owed what that one gets: `SIGKILL` once `SIGTERM` has had its grace
    /// ([`Driver::on_retire_escalate`]). One that has already timed out on
    /// `SIGTERM` is killed now, and waited for again.
    fn join_retirement(&mut self, reply: tokio::sync::oneshot::Sender<ApplyOutcome>) {
        match self.retire_reason {
            Some(RetireReason::Archive | RetireReason::AdoptedArchived) => {
                let _ = reply.send(ApplyOutcome::Refused("the session is being archived".to_string()));
                return;
            }
            Some(RetireReason::ApplySettings) if self.retire_stage == RetireStage::TimedOut => {
                // The waiters were answered when `SIGKILL`'s grace ran out,
                // and nothing will answer a new one.
                let _ = reply.send(ApplyOutcome::Refused(self.retire_timeout_message()));
                return;
            }
            Some(RetireReason::Idle) => {
                self.retire_reason = Some(RetireReason::ApplySettings);
                if self.retire_stage == RetireStage::TimedOut {
                    let pid = self.link.claude_pid();
                    tracing::warn!(session = %self.id, pid, "claude did not exit after SIGTERM; killing it so new settings can apply");
                    self.link.kill_claude(libc::SIGKILL);
                    self.retire_stage = RetireStage::Killed;
                    self.retire_deadline = Some(tokio::time::Instant::now() + self.stop_grace(RetireStage::Killed));
                }
            }
            // Joining a retirement for settings, or one `retire_for_settings`
            // is about to start.
            Some(RetireReason::ApplySettings) | None => {}
        }
        let (done, ended) = tokio::sync::oneshot::channel();
        self.retire_waiters.push(done);
        tokio::spawn(async move {
            let outcome = match ended.await {
                Ok(Err(refusal)) => ApplyOutcome::Refused(refusal.into_message()),
                // Answered by `finish`, or dropped with a driver that is gone:
                // either way no process holds the session any more.
                Ok(Ok(_)) | Err(_) => ApplyOutcome::Retired,
            };
            let _ = reply.send(outcome);
        });
    }
}

impl ClaudeCodeRuns {
    /// Have session `id`'s resident take the session's settings now; see
    /// [`Driver::apply_settings`]. [`ApplyOutcome::NotNeeded`] when no
    /// resident holds the session: the next message starts one under them.
    pub(crate) async fn apply_settings(&self, id: &str) -> ApplyOutcome {
        let tx = {
            let residents = self.residents.lock().expect("residents poisoned");
            match residents.get(id) {
                Some(handle) => handle.tx.clone(),
                None => return ApplyOutcome::NotNeeded,
            }
        };
        let (reply, answer) = tokio::sync::oneshot::channel();
        if tx.send(Cmd::ApplySettings { reply }).is_err() {
            // The driver has stopped reading: the process is gone.
            return ApplyOutcome::NotNeeded;
        }
        answer.await.unwrap_or(ApplyOutcome::NotNeeded)
    }
}
