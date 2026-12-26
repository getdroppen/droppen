//! Turn bookkeeping for [`Driver`]: published runs, phase and mirror updates, journal progress, and receipts.

use super::super::*;

impl Driver {
    // --------------------------------------------------------- bookkeeping

    /// Put a `Running` injection in the registry for the turn about to start.
    pub(in super::super) fn open_turn(&mut self) -> Arc<RunEntry> {
        self.seq += 1;
        let run = running_turn(&self.id);
        self.runs.host.publish_run(Source::Claude, &self.id, run.clone());
        run
    }

    /// The run to fail when a launch is stopped before it ever started a turn.
    ///
    /// [`ClaudeCodeRuns::start_resident`] put one there the moment the send
    /// was accepted, so that a session waiting on a cold CLI does not read as
    /// idle. That is the run whoever pressed Stop is looking at, so it is the
    /// one that has to be closed — opening a second would leave the first
    /// running for ever.
    pub(in super::super) fn launching_turn(&mut self) -> Arc<RunEntry> {
        match self.published_run() {
            Some(run) => {
                self.seq += 1;
                run
            }
            None => self.open_turn(),
        }
    }

    /// The `Running` injection this session already has, if it has one.
    ///
    /// Always one this driver is responsible for: a session with a resident is
    /// claimed, and nothing else may put a run against a claimed session. It is
    /// either the one the send path published while the CLI was starting, or the
    /// one adoption published while the replay was still arriving.
    pub(in super::super) fn published_run(&self) -> Option<Arc<RunEntry>> {
        self.runs.host.running_run(Source::Claude, &self.id)
    }

    /// Take back a run that was published for a turn there turns out not to be.
    ///
    /// Removed rather than closed: a turn that ended while this server was down
    /// needs no explanation, and a failure reported on every restart would be
    /// noise about something that went fine.
    pub(in super::super) fn withdraw_published_run(&self) {
        self.runs.host.withdraw_run(Source::Claude, &self.id);
    }

    /// Write a turn's outcome, tell the phone, and go back to idle.
    pub(in super::super) fn close_turn(&mut self, turn: &Turn, outcome: InjectionRunState, error: Option<String>) {
        // Every way a turn can end comes through here, which is why the journal
        // is cleared here rather than beside the `result` that usually does it:
        // an interrupted turn, a failed write and a dead process all have to
        // leave the record saying the same thing. The recording is written at
        // the same point and for the same reason, and so is the draft closed —
        // a no-op after the `result` that has already done it.
        self.pending_slash_model = None;
        self.note_progress(None);
        self.draft.end();
        let interrupted = {
            let mut state = turn.run.state.lock().expect("run state poisoned");
            state.state = outcome;
            state.error = error.clone();
            state.finished_at = Some(iso8601(std::time::SystemTime::now()));
            state.interrupted
        };
        let _ = turn.run.finished.send(true);
        // The phase goes back to idle *before* the notification, and the order is
        // the whole point: [`droppen_notify::push`] now reads the driver's own account of
        // the session, and a snapshot taken a line earlier would still say
        // `Working` — it would report the turn that just ended as still in
        // flight. After this line what is left in the snapshot is only what is
        // genuinely outstanding: a message queued behind this turn, or background
        // work claude is still minding.
        self.set_phase(Phase::Idle);
        // Taken here rather than inside the spawned task. `on_result` pumps the
        // next queued message the moment this returns, so a snapshot read
        // asynchronously would be a coin toss between this turn and the next.
        let driver = self.runs.host.driver_states_of(&*self.runs);
        // Once per turn, where the old model could only manage once per process.
        // A resident answering ten messages now sends ten notifications, and the
        // throttle in [`droppen_notify::push`] is what keeps that from being ten lines in
        // the notification shade.
        if let Some(alerts) = self.runs.host.alerts.get() {
            alerts.turn(
                self.runs.host.paths.clone(),
                Source::Claude,
                self.id.clone(),
                outcome,
                error,
                interrupted,
                driver,
            );
        }
    }

    /// Record that claude is alive and talking.
    pub(in super::super) fn touch(&mut self) {
        self.heard = Instant::now();
        self.shared.lock().expect("resident mirror poisoned").stalled = false;
    }

    pub(in super::super) fn set_phase(&self, phase: Phase) {
        let moved = {
            let mut shared = self.shared.lock().expect("resident mirror poisoned");
            let moved = shared.phase != phase;
            shared.phase = phase;
            if phase != Phase::Working {
                shared.stalled = false;
            }
            // The turn's clock: started by whatever leaves `Idle`, and not restarted
            // by a recovery that passes back through `Starting` mid-turn.
            match phase {
                Phase::Idle => shared.turn_started_at = None,
                Phase::Starting | Phase::Working => {
                    if shared.turn_started_at.is_none() {
                        shared.turn_started_at = Some(iso8601(SystemTime::now()));
                    }
                }
            }
            moved
        };
        // A turn opening or closing is the one change a page following the
        // session most wants to see, and no file says it: the transcript has
        // usually stopped moving by the time the turn is over. Left to the
        // feed's poll, "working" outlived the turn by up to two seconds.
        //
        // The feed reads the state on its own task, possibly before a caller
        // that moves the phase and then publishes the queue has got to the
        // second half — so the publish that follows pokes once more, and the
        // frame that settles is the whole of the change rather than half of it.
        if moved {
            self.phase_moved.store(true, std::sync::atomic::Ordering::Relaxed);
            self.runs.host.poke_feed(Source::Claude, &self.id);
        }
    }

    /// Say — or stop saying — that a settings change is waiting on background work.
    pub(in super::super) fn set_awaiting(&mut self, awaiting: bool) {
        self.awaiting_background = awaiting;
        if !awaiting {
            self.awaiting_since = None;
        }
        self.shared.lock().expect("resident mirror poisoned").awaiting_background = awaiting;
    }

    /// Whether a parked settings change has waited past the point of politeness.
    ///
    /// The park has no other way out. A parked driver sits at `Phase::Idle`, so
    /// [`ClaudeCodeRuns::interrupt_resident`] refuses it — there is no turn
    /// to stop — and the message at the head of the queue is neither delivered
    /// nor failed. Every release depends on the background set emptying, and
    /// the whole reason [`Driver::settle_background`] exists is that the set
    /// can be wrong about work that is not there.
    ///
    /// So there is a ceiling. Reaching it restarts the process, which does end
    /// whatever claude was genuinely minding — the trade this makes deliberately,
    /// because the alternative is a session that answers nothing, ever, and
    /// cannot be told to stop. It is loud in the log and on the row
    /// (`awaitingBackground`) for the whole wait, and `DROPPEN_AWAIT_BACKGROUND_MS=0`
    /// removes it for an installation that would rather wait for ever.
    pub(in super::super) fn waited_long_enough(&mut self) -> bool {
        let Some(limit) = self.runs.await_background else { return false };
        let since = *self.awaiting_since.get_or_insert_with(Instant::now);
        if since.elapsed() < limit {
            return false;
        }
        tracing::warn!(
            session = %self.id,
            tasks = self.background.len(),
            waited = ?since.elapsed(),
            "a settings change has waited for background work past the limit; restarting claude anyway"
        );
        self.awaiting_since = None;
        true
    }

    pub(in super::super) fn publish(&self) {
        {
            let mut shared = self.shared.lock().expect("resident mirror poisoned");
            shared.queued = self.delivered_ahead.len() + self.queue.len();
            shared.queued_messages = self.backlog(Pending::preview);
            shared.background = self.background.len();
            shared.tasks = self.background.wire();
            shared.question = self.asked.first().map(|question| question.request_id.clone());
            shared.permission = self.pending_permissions.first().map(|perm| perm.request_id.clone());
            shared.model = self.live.as_ref().and_then(Fingerprint::running_name).map(str::to_owned);
            shared.permission_mode = self.shown_permission();
            shared.requested_permission_mode = self.requested_permission();
            shared.scheduled = Some(self.scheduled.active_count(Instant::now()));
        }
        // Only after a phase change: see `set_phase`. Everything else published
        // here waits for the feed's own poll, as it always has.
        if self.phase_moved.swap(false, std::sync::atomic::Ordering::Relaxed) {
            self.runs.host.poke_feed(Source::Claude, &self.id);
        }
    }

    /// The permission mode the live process runs in, as the picker names it.
    ///
    /// The process' own word first ([`Driver::cli_permission`]), then the
    /// command line's; `None` only for a process nothing has described yet.
    /// See [`Fingerprint::running_permission`].
    pub(in super::super) fn running_permission(&self) -> Option<String> {
        match &self.live {
            Some(live) => live.running_permission(self.cli_permission.as_deref()),
            None => self.cli_permission.clone(),
        }
    }

    /// The permission mode the mirror says the live process runs in: its own
    /// word ([`Driver::running_permission`]), except while a switch of it is
    /// outstanding or left it adrift, when it is the mode from before that
    /// switch. See [`super::super::permission_switch`].
    pub(in super::super) fn shown_permission(&self) -> Option<String> {
        match self.switch.shown() {
            Some(before) => Some(before.to_owned()),
            None => self.running_permission(),
        }
    }

    /// The permission mode the live process was asked to run in on its command
    /// line (`--permission-mode`, else `default`) or by the last switch that
    /// took; `None` for instant chats, and initially `None` for adopted
    /// pre-upgrade processes whose launch flags were not recorded (after
    /// `take_settings` adopts the first message's fingerprint, this reports
    /// that message's mode even though the process may have been launched
    /// under another flag).
    ///
    /// `None` as well while the mode shown differs from it in a way nothing
    /// vouches for ([`PermissionSwitch::vouches`]): a switch an earlier server
    /// made may have asked the process for the mode it shows. A client reads a
    /// requested mode that differs from the one in force as the CLI's own
    /// downgrade, which a restart cannot cure; this one a restart does.
    ///
    /// [`PermissionSwitch::vouches`]: super::super::permission_switch::PermissionSwitch::vouches
    pub(in super::super) fn requested_permission(&self) -> Option<String> {
        let requested = self.live.as_ref().and_then(Fingerprint::requested_permission)?;
        match self.shown_permission() {
            Some(shown) if shown != requested && !self.switch.vouches(Some(shown.as_str()), Some(requested.as_str())) => None,
            _ => Some(requested),
        }
    }

    /// Take the permission mode a `system:init` or `system:status` reported.
    /// A report that names none leaves the last word standing, and a report
    /// that changes neither the mode shown nor the one published as requested
    /// — one that repeats them, or one read while a switch holds the mirror —
    /// does not republish or poke the feed. Any report is the process' latest
    /// word, a repeated one included: one that ends a doubt can restore the
    /// requested mode with the mode shown unchanged.
    pub(in super::super) fn note_cli_permission(&mut self, reported: Option<String>) {
        let Some(reported) = reported else { return };
        let before = (self.shown_permission(), self.requested_permission());
        self.switch.heard();
        self.cli_permission = Some(reported);
        let after = (self.shown_permission(), self.requested_permission());
        if after != before {
            tracing::debug!(session = %self.id, from = ?before.0, to = ?after.0, "claude reported a permission mode change");
            self.publish();
            if !self.replaying {
                self.runs.host.poke_feed(Source::Claude, &self.id);
            }
        }
    }

    /// Everything outstanding, in the order it will run.
    ///
    /// One function for the two shapes a backlog is written in — the mirror's
    /// and the journal's — because the *order* is the part that has to agree,
    /// and a second hand-rolled chain is how it would stop agreeing. Steered
    /// first, then the queue, each entry told which it was.
    pub(in super::super) fn backlog<T>(&self, shape: impl Fn(&Pending, bool) -> T) -> Vec<T> {
        self.delivered_ahead
            .iter()
            .map(|pending| shape(pending, true))
            .chain(self.queue.iter().map(|pending| shape(pending, false)))
            .collect()
    }

    /// Write down what this resident is in the middle of.
    ///
    /// The disk counterpart of [`Driver::publish`], and the difference between
    /// them is who is asking: `publish` answers this server's own readers, while
    /// this answers the *next* server's. Called wherever the queue or the turn
    /// moves, and it restates both every time rather than tracking which changed
    /// — the record is small, and a rule of "always both" cannot leave one of
    /// them stale.
    pub(in super::super) fn note_progress(&self, turn_at: Option<u64>) {
        self.runs
            .host
            .journal
            .mark_progress(&self.record, turn_at, &self.backlog(Pending::recorded));
    }

    /// Write down what the process this driver is holding is running.
    ///
    /// Only ever a correction, and only from the two places that can know
    /// better than the spawn did: the settings taken off the first message an
    /// adopted resident is given, and the model name `system:init` resolved. A
    /// driver that still knows nothing writes nothing rather than writing the
    /// default, which is the whole distinction this change turns on.
    pub(in super::super) fn note_fingerprint(&self) {
        let Some(live) = self.live.as_ref() else { return };
        self.runs.host.journal.mark_fingerprint(&self.record, live);
    }

    /// Tell the receipt store what became of a message — a no-op for one no
    /// client named. See [`droppen_provider::receipts`].
    pub(in super::super) fn receipt(&self, pending: &Pending, status: ReceiptStatus) {
        self.runs.host.note_receipt(Source::Claude, &self.id, &pending.id, status);
    }

    /// Report a message that will never be delivered, as its own failed turn.
    ///
    /// The message is already out of the queue; what is left is telling the
    /// person who sent it, and a failed injection is the only channel this
    /// session has for that.
    pub(in super::super) fn fail_message(&mut self, why: &str) {
        let turn = Turn {
            run: self.open_turn(),
            at: self.link.at(),
            seq: self.seq,
            ladder: None,
            provisional: false,
            rotation_attempt: 0,
            asked_at_ms: None,
        };
        self.close_turn(&turn, InjectionRunState::Failed, Some(why.to_string()));
    }
}
