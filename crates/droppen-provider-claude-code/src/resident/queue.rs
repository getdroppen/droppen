//! Command handling, steering, the interrupt ladder, and the settle of steered turns.

mod delivery;
mod pump;

use super::*;
pub(super) use delivery::AbsorbWatch;

impl Driver {
    // ------------------------------------------------------------ commands

    pub(super) async fn on_command(&mut self, command: Cmd) {
        match command {
            Cmd::Deliver {
                pending,
                placement,
                recorded,
            } => {
                if self.retiring {
                    // M1: a send arriving during an archive retirement must
                    // NOT cold-resume onto the archived session.
                    if self.retire_reason == Some(RetireReason::Archive) {
                        let _ = recorded.send(LandOutcome::Rejected(
                            "Claude session is being archived; unarchive it before sending a message".to_string(),
                        ));
                        return;
                    }
                    // M3: once the last signal's grace has timed out, fail
                    // immediately rather than hanging forever.
                    if self.retire_stage == RetireStage::TimedOut {
                        let _ = recorded.send(LandOutcome::Rejected(self.retire_timeout_message()));
                        return;
                    }
                    // Idle / boot retirement still shutting down: park
                    // `recorded` until `finish()` releases `lease` and
                    // `residents`, then drop it so `deliver_with_cold` cleanly
                    // cold-resumes on pass 2 without hitting `ClaimError::Busy`.
                    self.parked_deliveries.push(recorded);
                    return;
                }
                self.idle_since = None;
                self.cancel_boot_retire_waiter();
                self.idle_guard.clear_async_guard();
                if let Some(hold) = self.take_hold() {
                    self.release_hold(hold, Some(&pending), "a new message was sent");
                }
                // The queue holds only what is written nowhere yet, so its head
                // is the next message the pump takes: behind the steered ones,
                // which are in claude's stdin already.
                let at = placement.index(0, self.queue.len());
                self.queue.insert(at, *pending);
                self.publish();
                // Recorded before it is pumped, so a message that ends up
                // waiting behind a turn is on disk from the moment it arrives
                // rather than from whenever the turn in front of it ends. The
                // pump rewrites it a moment later if it goes straight in.
                self.note_progress(self.turn.as_ref().map(|turn| turn.at));
                // The turn it lands behind, stopped in this same step: a
                // `result` read in between would otherwise end that turn by
                // itself and hand the stop to this message's own.
                let interrupted = placement.interrupt && self.turn.is_some();
                // And only now may the send be answered: the commit above has
                // returned, so a server killed after the `200` leaves this
                // message where the next one reads. Before the pump, because a
                // pump that has to respawn for it can take seconds, and the
                // message is already safe.
                let _ = recorded.send(LandOutcome::Landed(Landed {
                    position: self.delivered_ahead.len() + at + 1,
                    interrupted,
                }));
                if interrupted {
                    self.interrupt().await;
                }
                self.pump().await;
            }
            Cmd::Drop { qid, reply } => {
                let outcome = self.drop_queued(&qid).await;
                let _ = reply.send(outcome);
            }
            Cmd::Steer { qid, reply } => {
                let outcome = self.steer(&qid).await;
                let _ = reply.send(outcome);
            }
            Cmd::Interrupt => self.interrupt().await,
            Cmd::StopTask { task_id } => self.stop_task(&task_id).await,
            Cmd::Escalate { turn, rung } => self.escalate(turn, rung),
            Cmd::Settle { turn } => self.settle_delivered(turn).await,
            Cmd::Absorb { nudged } => self.on_absorb(nudged).await,
            Cmd::Recheck => self.recheck_hold().await,
            Cmd::Answer {
                request_id,
                reply,
                by,
                respond,
            } => {
                let outcome = self.answer(&request_id, reply, by).await;
                let _ = respond.send(outcome);
            }
            Cmd::RespondPermission {
                request_id,
                reply,
                by,
                respond,
            } => {
                let outcome = self.respond_permission(&request_id, reply, by).await;
                let _ = respond.send(outcome);
            }
            Cmd::Retire { reason, ack, done } => {
                if ack.as_ref().is_some_and(tokio::sync::oneshot::Sender::is_closed) {
                    #[cfg(any(test, feature = "test-support"))]
                    self.runs.note_retire_dropped_closed();
                    return;
                }
                if self.retiring {
                    let refusal = if self.retire_stage == RetireStage::TimedOut {
                        Some(droppen_provider::ArchiveRefusal::Other(self.retire_timeout_message()))
                    } else if reason == RetireReason::Archive && self.retire_reason == Some(RetireReason::ApplySettings) {
                        // Taking the retirement over would drop the `SIGKILL`
                        // the settings change is owed and skip the checks an
                        // archive makes of a live process: refused, to be
                        // asked again once the process has gone.
                        Some(droppen_provider::ArchiveRefusal::Busy(ARCHIVE_WHILE_APPLYING_ERR.to_string()))
                    } else {
                        None
                    };
                    if let Some(refusal) = refusal {
                        if let Some(tx) = ack {
                            let _ = tx.send(Err(refusal));
                        } else if let Some(tx) = done {
                            let _ = tx.send(Err(refusal));
                        }
                        return;
                    }
                    if let Some(tx) = ack {
                        if tx.send(Ok(())).is_err() {
                            #[cfg(any(test, feature = "test-support"))]
                            self.runs.note_retire_dropped_closed();
                            return;
                        }
                    }
                    if reason == RetireReason::Archive {
                        // M1: upgrading an in-progress idle retirement to Archive
                        // rejects any deliveries already parked so they cannot
                        // spawn a replacement after the archive marker lands.
                        self.retire_reason = Some(RetireReason::Archive);
                        for tx in self.parked_deliveries.drain(..) {
                            let _ = tx.send(LandOutcome::Rejected(
                                "Claude session is being archived; unarchive it before sending a message".to_string(),
                            ));
                        }
                    }
                    if let Some(tx) = done {
                        self.retire_waiters.push(tx);
                    }
                    return;
                }
                if reason == RetireReason::Archive {
                    let now = Instant::now();
                    self.scheduled.prune_expired(now);
                    // N3: Archive refuses ONLY genuinely busy sessions (active turn,
                    // queue, pending prompts, or tracked background tasks — matching
                    // Codex and ACP). Session-only scheduled tasks and non-MCP
                    // descendant processes do NOT block archive and never depend on
                    // fail-closed process probing: scheduled tasks are cancelled,
                    // children are recorded best-effort, and both are returned in
                    // `ArchiveCleanup` so UI and MCP callers see what was cleaned up.
                    let busy = self.turn.is_some()
                        || !self.ready
                        || self.replaying
                        || !self.queue.is_empty()
                        || !self.delivered_ahead.is_empty()
                        || self.hold.is_some()
                        || self.awaiting_user()
                        || !self.background.is_empty()
                        || self.awaiting_background;
                    if busy {
                        let refusal = droppen_provider::ArchiveRefusal::Busy(ARCHIVE_BUSY_ERR.to_string());
                        if let Some(tx) = ack {
                            let _ = tx.send(Err(refusal));
                        } else if let Some(tx) = done {
                            let _ = tx.send(Err(refusal));
                        }
                        return;
                    }
                    let child_targets = match self.non_mcp_children().await {
                        Ok(list) => list,
                        Err(()) => {
                            tracing::warn!(
                                session = %self.id,
                                "could not read process table while archiving Claude session; proceeding with graceful retirement"
                            );
                            Vec::new()
                        }
                    };
                    // Commit acceptance atomically before mutating scheduled tasks
                    // or starting retirement: if the caller already timed out or
                    // disconnected while we snapshotted children, drop with zero
                    // side effects.
                    if let Some(tx) = ack {
                        if tx.send(Ok(())).is_err() {
                            #[cfg(any(test, feature = "test-support"))]
                            self.runs.note_retire_dropped_closed();
                            return;
                        }
                    }
                    let cancelled_scheduled_tasks = self.scheduled.active_descriptions(now);
                    if !cancelled_scheduled_tasks.is_empty() {
                        tracing::info!(
                            session = %self.id,
                            tasks = %cancelled_scheduled_tasks.join(", "),
                            "cancelling session-only scheduled tasks on archive"
                        );
                        self.scheduled.clear();
                    }
                    if !child_targets.is_empty() {
                        let labels: Vec<String> = child_targets.iter().map(|c| c.safe_label()).collect();
                        tracing::info!(
                            session = %self.id,
                            children = %labels.join("; "),
                            "archiving Claude session with running non-MCP child processes"
                        );
                    }
                    self.retire_claude_pid = self.link.claude_pid();
                    self.retire_child_targets = child_targets;
                    self.retire_cleanup = droppen_provider::ArchiveCleanup {
                        cancelled_scheduled_tasks,
                        terminated_children: Vec::new(),
                        surviving_children: Vec::new(),
                        force_killed: None,
                    };
                } else if let Some(tx) = ack {
                    if tx.send(Ok(())).is_err() {
                        #[cfg(any(test, feature = "test-support"))]
                        self.runs.note_retire_dropped_closed();
                        return;
                    }
                }
                if let Some(tx) = done {
                    self.retire_waiters.push(tx);
                }
                let _ = self.begin_retire(reason).await;
            }
            Cmd::BootRetirePermit(permit) => {
                self.on_boot_retire_permit(permit).await;
            }
            Cmd::RefreshMcp => self.on_refresh_mcp().await,
            Cmd::ApplySettings { reply } => self.apply_settings(reply).await,
            Cmd::PermissionPicked { permission, beside } => self.on_permission_picked(&permission, &beside).await,
            Cmd::SwitchTimedOut { request_id } => self.on_switch_timeout(&request_id).await,
        }
    }

    /// Take a message out of the queue before it is written anywhere.
    ///
    /// Only ever the queue: a message that has been steered is in claude's
    /// stdin and there is no taking it back, and one whose turn has started is
    /// not this driver's to cancel — that is what Stop is for.
    async fn drop_queued(&mut self, qid: &str) -> QueueOutcome {
        if self.delivered_ahead.iter().any(|pending| pending.id == qid) {
            return QueueOutcome::AlreadySteered;
        }
        let Some(at) = self.queue.iter().position(|pending| pending.id == qid) else {
            return QueueOutcome::Unknown;
        };
        let dropped = self.queue.remove(at).expect("the index came from this queue");
        tracing::info!(session = %self.id, qid, bytes = dropped.text.len(), "a queued message was withdrawn before it went in");
        self.receipt(&dropped, ReceiptStatus::Failed);
        self.publish();
        self.note_progress(self.turn.as_ref().map(|turn| turn.at));
        // The head of the queue is what a settings-change park waits for, so
        // removing it has to let the driver ask the question again: otherwise a
        // session sits `awaitingBackground` for a message that is gone.
        self.pump().await;
        QueueOutcome::Done
    }

    /// Write a queued message to claude now, ahead of the turn in flight.
    ///
    /// The point of the whole feature: a user watching an agent go the wrong way
    /// wants the correction *in this turn's context*, not in twenty minutes when
    /// the turn ends. claude buffers a `user` line written mid-turn and runs it
    /// as the next turn, so this is a delivery, not an interruption — nothing in
    /// flight is disturbed, and the message runs before anything still queued.
    ///
    /// A message that wants different settings is not written anywhere: it
    /// needs a *different process*, and there is no stdin to write it to that
    /// would mean what the caller asked for. From idle the steer becomes that
    /// restart instead of a refusal — see [`Driver::restart_for_steer`].
    async fn steer(&mut self, qid: &str) -> QueueOutcome {
        if self.delivered_ahead.iter().any(|pending| pending.id == qid) {
            return QueueOutcome::AlreadySteered;
        }
        let Some(at) = self.queue.iter().position(|pending| pending.id == qid) else {
            return QueueOutcome::Unknown;
        };
        // The process' permission mode is being switched, and a line written
        // now would run in whichever mode wins: it waits, for milliseconds.
        if self.switch.is_pending() {
            return QueueOutcome::Refused {
                reason: "the session's permission mode is switching; try again in a moment".to_string(),
            };
        }
        // "Now" overrides a queue held after a limit, as it overrides a park.
        if let Some(hold) = self.take_hold() {
            self.release_hold(hold, None, "a held message was steered");
        }
        if !self.takes(&self.queue[at].fingerprint) && !self.window_waits_for_background(&self.queue[at].fingerprint).await {
            return self.restart_for_steer(at).await;
        }
        // Before the write, so the fold this message may become cannot land in
        // the transcript ahead of where it is read from: see `absorb`. Taken
        // afresh when nothing else is outstanding, so a fold from an earlier
        // life of the same words — a message requeued off a dead process and
        // steered again — is behind the anchor; kept when something is, since
        // the older anchor is what still covers that.
        if self.delivered_ahead.is_empty() || !self.absorb_anchored() {
            self.anchor_absorb().await;
        }
        let pending = self.queue.remove(at).expect("the index came from this queue");
        let (message, delivery) = match self.user_line_for(&pending).await {
            Ok(prepared) => prepared,
            Err(why) => {
                self.receipt(&pending, ReceiptStatus::Failed);
                self.fail_message(&why);
                return QueueOutcome::Done;
            }
        };
        if let Err(error) = self.link.send_line(&message).await {
            // Nothing was written, so nothing was delivered: the message goes
            // back exactly where it was and the caller is told to try again.
            // The recv loop is about to see the same broken link and recover,
            // which is what will eventually deliver it.
            tracing::warn!(session = %self.id, qid, %error, "cannot steer a message into claude");
            self.queue.insert(at, pending);
            return QueueOutcome::Unreachable;
        }
        tracing::info!(session = %self.id, qid, "a queued message was steered into the turn in flight");
        // Only after the line went in. A failed steer returns above and leaves
        // no row; the retry replaces the row under the same queue id.
        if let Some(delivery) = &delivery {
            self.record_delivery(delivery);
        }
        // In claude's stdin is handed over, whatever turn it ends up running in.
        self.receipt(&pending, ReceiptStatus::Sent);
        // The same reason [`Driver::pump`] takes one: a message steered here
        // fits the running process, or differs from it only in an auto-compact
        // window it keeps while it minds background work, so it describes the
        // process — or the one the account now asks for — and that is what a
        // re-attached driver needs before it can respawn anything.
        //
        // The *fingerprint* is pointedly not taken here, and the asymmetry is
        // the whole point of a steer: this message jumps the queue. Everything
        // the pump's take-once could re-judge is behind the message that healed
        // an unknown live and brings a recipe of its own; a steer is the one
        // thing that puts a message in front of messages inherited under an
        // unknown fingerprint, and narrowing live from it would fail them for
        // settings nobody ever compared them against. The recipe is only ever
        // added information, so it is safe on any order.
        if self.recipe.is_none() {
            self.recipe = pending.recipe.clone();
        }
        self.delivered_ahead.push_back(pending);
        self.arm_absorb();
        self.publish();
        self.note_progress(self.turn.as_ref().map(|turn| turn.at));
        // A steer into an *idle* resident — the queue was parked behind a
        // settings change, or the process is still starting — has nothing to
        // wait for, so its turn opens here rather than at the next `result`.
        self.pump().await;
        QueueOutcome::Done
    }

    /// Steer a message the running process cannot answer: restart for it now.
    ///
    /// The button this is behind means *get on with it*, and the case it exists
    /// for is a queue parked behind background work. A settings change waits at
    /// the head of the queue while claude minds a task — see [`Driver::pump`] —
    /// and that wait is bounded by `await_background`, which is thirty minutes.
    /// A long-lived background shell holds the whole of it.
    ///
    /// Every settings change used to be refused here, which left that user with
    /// no way out at all: the driver is `Idle` while it is parked, so Stop
    /// refuses it; the message cannot be delivered, because it does not fit the
    /// process; and the only remaining moves were to wait out the ceiling or
    /// throw the message away. Pressing the one button that says "now" is the
    /// clearest possible statement that the background work is worth less than
    /// the message, so from idle it is taken at its word and the restart
    /// happens — the confirmation the UI asks for first is where that choice is
    /// actually made.
    ///
    /// Two cases still cannot be served, and both keep the old answer:
    ///
    /// * a **turn in flight**, because a process is only ever replaced from
    ///   idle: doing it here would kill the turn the user is watching, which is
    ///   not what they asked for. It becomes possible the moment the turn ends,
    ///   by itself.
    /// * a message with **no recipe**, read back from a journal that cannot
    ///   hold the environment it needs. There is nothing to spawn from, and the
    ///   pump fails it out loud when it reaches the head.
    ///
    /// Both carry what differs, because a refusal that does not name the
    /// setting in the way is a mystery rather than a message.
    pub(super) async fn restart_for_steer(&mut self, at: usize) -> QueueOutcome {
        // `live` is `Some` by construction: an unknown fingerprint accepts every
        // message, so nothing reaches here without two of them to compare. Two
        // that agree mean the process' mode is what is in doubt: see
        // [`Driver::takes`].
        let wanted = &self.queue[at].fingerprint;
        let differences = match &self.live {
            Some(live) if wanted.satisfied_by(live) => format!(
                "permission mode {}, which a switch that did not settle may have taken this process out of",
                wanted.permission.as_deref().unwrap_or("none")
            ),
            Some(live) => wanted.differences(live),
            None => "different settings".to_string(),
        };
        if self.turn.is_some() {
            return QueueOutcome::NeedsRestart { differences };
        }
        let Some(wanted) = self.queue[at].recipe.clone() else {
            return QueueOutcome::NeedsRestart { differences };
        };
        let pending = self.queue.remove(at).expect("the index came from this queue");
        tracing::info!(
            session = %self.id,
            qid = %pending.id,
            tasks = self.background.len(),
            %differences,
            "a queued message that needs a different process was steered; restarting for it now"
        );
        if !self.respawn_for(pending, &wanted).await {
            // Nothing started. `fatal` is set, the link is closed, and the
            // driver's own loop is winding the session up — the message is at
            // the head of a queue that goes with it, which is exactly what
            // `Unreachable` tells the caller.
            return QueueOutcome::Unreachable;
        }
        self.pump().await;
        QueueOutcome::Done
    }

    /// Ask claude to end the turn, and arm the ladder in case it will not.
    ///
    /// # What Stop does not stop
    ///
    /// Only the turn in flight. A message that was *steered* is already in
    /// claude's stdin, and nothing in this server can reach into another
    /// process' buffer to take it out: the CLI will run it as the next turn,
    /// interrupt or no interrupt. That is the price of steering being a
    /// delivery rather than an interruption, and it is why the row keeps
    /// showing those messages as outstanding — a user who stops a turn and sees
    /// another one start is watching something they asked for.
    ///
    /// Pressing Stop again ends that turn too, which is the way out.
    ///
    /// A Stop pressed during the launch window skips the polite rung entirely.
    /// The request is a line of stdin, and nothing reads a resident's stdin
    /// before `system:init` — so sending it would be asking a process that is
    /// not listening, and then waiting the full rung for an answer that cannot
    /// come. The ladder is armed instead, which gives the launch one step's
    /// grace to finish on its own before the first signal.
    pub(super) async fn interrupt(&mut self) {
        if self.turn.is_none() {
            if self.ready {
                return; // idle between turns: there is nothing to stop
            }
            tracing::info!(session = %self.id, "stop pressed before claude said it was listening; arming the signal ladder");
            let run = self.launching_turn();
            let seq = self.seq;
            run.state.lock().expect("run state poisoned").interrupted = true;
            // No prompt has been written, so there is no offset to mark: this
            // turn exists to be stopped, not to be reconstructed after a restart.
            self.turn = Some(Turn {
                run,
                at: self.link.at(),
                seq,
                ladder: Some(0),
                provisional: false,
                rotation_attempt: 0,
            });
            self.set_phase(Phase::Working);
            self.arm(seq, 1, false);
            return;
        }
        // A stop takes back the turn, and the question the turn is blocked on
        // with it: claude withdraws it once the interrupt lands, and an answer
        // from a second screen in the meantime must not go in after the stop.
        self.close_questions(QuestionState::Cancelled, "the turn was stopped");
        let Some(turn) = &mut self.turn else { return };
        if turn.ladder.is_some() {
            return; // already asked; the rungs are already running
        }
        turn.ladder = Some(0);
        turn.run.state.lock().expect("run state poisoned").interrupted = true;
        let seq = turn.seq;
        let provisional = turn.provisional;
        let request = StdinLine::ControlRequest {
            request_id: format!("int-{}", new_uuid()),
            request: ControlRequest::Interrupt,
        }
        .line();
        // Arm the signal ladder before awaiting the stdin write so a wedged
        // process whose pipe is full still escalates on schedule.
        self.arm(seq, 1, provisional);
        if let Err(error) = self.link.send_line(&request).await {
            tracing::warn!(session = %self.id, %error, "cannot ask claude to stop; the ladder will have to do it");
        }
    }

    /// Ask claude to stop one background task, and nothing else.
    ///
    /// The CLI's own `stop_task` control request, which is a different verb from
    /// [`Driver::interrupt`] in every way that matters: it names a task, it does
    /// not touch the turn in flight, and it has no ladder behind it. There is
    /// nothing to escalate *to* — a signal reaches the process group, which is
    /// the CLI and every other task it is minding, so the only honest failure
    /// mode for a request about one child is to have not worked.
    ///
    /// Fire-and-forget on purpose. The answer to "did it stop" is not the
    /// `control_response` — that says the request was accepted, and claude
    /// answers success even for a task it cannot find — it is the
    /// `background_tasks_changed` snapshot that arrives a moment later without
    /// the task in it. That snapshot is the only thing this server ever believed
    /// about which tasks are alive, so a stop that did not take shows up as a
    /// row that is simply still there, which is the truth.
    ///
    /// Nothing reads a resident's stdin before `system:init`, so a request sent
    /// during the launch window would be dropped on the floor. A background task
    /// cannot exist before the process that published it is up, so this is a
    /// guard against races rather than a case with a user behind it.
    async fn stop_task(&mut self, task_id: &str) {
        if !self.ready {
            tracing::info!(session = %self.id, task = %task_id, "cannot stop a task before claude says it is listening");
            return;
        }
        let request = StdinLine::ControlRequest {
            request_id: format!("stop-{}", new_uuid()),
            request: ControlRequest::StopTask { task_id },
        }
        .line();
        if let Err(error) = self.link.send_line(&request).await {
            tracing::warn!(session = %self.id, task = %task_id, %error, "cannot ask claude to stop that task");
        }
    }

    /// Signal claude's process group, one rung harder than last time.
    ///
    /// Reached only when the polite request produced no `result`, which for a
    /// healthy CLI it always does — so every rung below is a report that
    /// something is wedged, and is logged as one.
    fn escalate(&mut self, turn: u64, rung: u8) {
        // A rung that comes due after its turn has ended is exactly what
        // success looks like: the request worked and the timer lost the race.
        if self.turn.as_ref().map(|turn| turn.seq) != Some(turn) {
            return;
        }
        let (name, signal) = match rung {
            1 => ("SIGINT", libc::SIGINT),
            2 => ("SIGTERM", libc::SIGTERM),
            _ => ("SIGKILL", libc::SIGKILL),
        };
        tracing::warn!(session = %self.id, rung, signal = name, "claude did not stop when asked; escalating");
        if let Some(turn) = &mut self.turn {
            turn.ladder = Some(rung);
        }
        self.link.kill_claude(signal);
        if rung < 3 {
            self.arm(turn, rung + 1, false);
        }
    }

    /// Schedule the next rung, without holding the driver up for it.
    fn arm(&self, turn: u64, rung: u8, provisional: bool) {
        let tx = self.tx.clone();
        let wait = ladder_wait(self.runs.host.interrupt_step, self.runs.steer_settle, rung, provisional);
        tokio::spawn(async move {
            tokio::time::sleep(wait).await;
            let _ = tx.send(Cmd::Escalate { turn, rung });
        });
    }

    /// Decide what became of a steered message whose turn has proved nothing.
    ///
    /// Two conditions, and both are needed:
    ///
    /// * **no `init`** for this turn. That is the positive signal — a buffered
    ///   message is always answered with one — and it is what
    ///   [`Driver::on_init`] clears `provisional` on;
    /// * **silence** for the whole window. Belt to the init's braces: anything
    ///   at all on stdout, background chatter included, pushes the decision out
    ///   rather than risking a verdict against a CLI that is mid-sentence.
    ///
    /// When both hold, the message was answered inside the turn it was handed
    /// to. The turn is closed `Ok` — the work really did happen, and the person
    /// who sent it has already read the answer — and the queue behind it moves.
    /// The alternative, which is what shipped and what a live session died of,
    /// is a turn nobody will ever close.
    ///
    /// A Stop pressed inside the window is not overridden: the ladder is armed
    /// against this turn's sequence number, so closing the turn here disarms it
    /// on its own — see [`Driver::escalate`] — and a process that was going to
    /// be signalled for a turn that had already finished is left alone instead.
    async fn settle_delivered(&mut self, seq: u64) {
        let Some(turn) = self.turn.as_ref().filter(|turn| turn.seq == seq && turn.provisional) else {
            return; // ended, replaced, or claude said `init` and proved it real
        };
        let window = self.runs.steer_settle;
        let quiet = self.heard.elapsed();
        if quiet < window {
            // claude is talking; ask again once the silence would be long
            // enough. Re-armed rather than looped so the driver stays free to
            // answer the very lines this is waiting on, and floored so that a
            // stream arriving exactly at the edge of the window cannot turn
            // this into a spin.
            self.arm_settle(turn.seq, (window - quiet).max(SETTLE_RECHECK));
            return;
        }
        let turn = self.turn.take().expect("checked just above");
        tracing::info!(
            session = %self.id,
            ?window,
            "claude never opened a turn for the steered message; it was answered inside the turn it was handed to"
        );
        self.close_turn(&turn, InjectionRunState::Ok, None);
        self.pump().await;
    }
}

/// How long the interrupt ladder waits before firing `rung` (1 = SIGINT,
/// 2 = SIGTERM, 3 = SIGKILL).
///
/// Each rung doubles `step` (`1 s -> 2 s -> 4 s` at the default 1 s step) so
/// the first signal arrives promptly without rushing straight to `SIGKILL`.
/// For a provisional turn still waiting on `steer_settle`, rung 1 waits past
/// the settle window so an already-finished turn closes quietly instead of
/// being signalled.
pub(super) fn ladder_wait(step: Duration, steer_settle: Duration, rung: u8, provisional: bool) -> Duration {
    let shift = u32::from(rung.saturating_sub(1)).min(4);
    let wait = step.saturating_mul(1u32 << shift);
    if rung == 1 && provisional {
        wait.max(steer_settle.saturating_add(step))
    } else {
        wait
    }
}

#[cfg(test)]
mod ladder_tests;
