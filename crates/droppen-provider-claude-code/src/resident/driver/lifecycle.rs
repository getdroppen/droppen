//! Watchdog, idle shutdown, non-MCP child checks, and graceful and archived-session retirement for [`Driver`].

use super::super::*;

impl Driver {
    // ------------------------------------------------------------ watchdog

    /// Notice a turn that has gone quiet, and do nothing about it.
    ///
    /// The watchdog this replaces ended a run that made no progress for twenty
    /// minutes, which against a resident would mean killing every session that
    /// is merely between messages. It was also wrong for the case it was
    /// written for: a build, a test suite or a background agent can legitimately
    /// produce nothing for an hour, and a watchdog that kills them destroys work
    /// nobody can get back.
    ///
    /// So this marks and never kills, and only while a turn is in flight — a
    /// process that has not reached `system:init` counts, because a launch that
    /// never finishes is exactly as stuck. The mark is what a Stop button is
    /// offered beside; the decision stays the user's.
    pub(in super::super) async fn watchdog(&mut self) {
        // A queue held after a limit asks its question again every tick: has
        // the limit lifted, or has an account freed up?
        if self.hold.is_some() {
            self.recheck_hold().await;
        }
        // Waiting on the user is neither a stall nor a ghost, and certainly not
        // idle. claude says nothing at all while a question is open — that is
        // what blocked means — and the transcript, asked whether a turn is in
        // flight, reads a tail ending on `AskUserQuestion` as "waiting for
        // input". Both are right, and either one acted on would throw away the
        // turn the question belongs to and push the queue into the middle of
        // it. The user takes as long as they take.
        if self.retiring {
            return;
        }
        // L-e: single periodic evaluation for archived residents (handles both
        // idle archived sessions and stale archived sessions stuck on a turn or
        // prompt past `stale_archived_after`, even when `DROPPEN_RESIDENT_IDLE_MS=0`).
        if !self.replaying && (self.archived_at_attach || crate::sessions::claude::archive::is_claude_archived(&self.runs.host.paths, &self.id)) {
            self.check_archived_on_settle().await;
            if self.retiring {
                return;
            }
        }
        if self.awaiting_user() {
            self.idle_since = None;
            return;
        }
        if self.turn.is_none() && self.ready {
            // Idle: no stall clock runs at all. Two other things do, and both
            // are about a process with nothing to do rather than a turn with
            // nothing to show.
            if self.awaiting_background {
                // The parked settings change. Woken by an event when there is
                // one, but the mtime signal in `minding_background` has no event
                // behind it, so something has to come back and ask again.
                self.pump().await;
            }
            self.idle_or_mcp_shutdown().await;
            return;
        }
        self.idle_since = None;
        if self.heard.elapsed() < self.runs.stall_after {
            return;
        }
        // The transcript is the other half of "quiet": a turn writing tool
        // results is making progress even while the stream-json side is silent.
        if let Some(progress) = self.runs.last_write(&self.id).await {
            if progress > self.heard {
                self.heard = progress;
            }
        }
        if self.heard.elapsed() < self.runs.stall_after {
            return;
        }
        // Quiet on both channels for long enough to be worth a second opinion,
        // and the transcript is the one witness that can give it. A turn it says
        // is not happening is a turn this driver reconstructed from something
        // that was not work — a `system` line after the last `result`, a replay
        // gap, a stale turn mark — and such a turn never ends on its own: the
        // `result` that would close it was written before this server attached.
        // The queue behind it would wait for ever, which is the failure this is
        // here to stop; getting it wrong the other way costs one turn re-read as
        // idle after ten minutes of total silence.
        if self.turn.is_some() && self.transcript_is_between_turns().await {
            self.discard_ghost_turn().await;
            return;
        }
        let mut shared = self.shared.lock().expect("resident mirror poisoned");
        if !shared.stalled {
            shared.stalled = true;
            drop(shared);
            tracing::warn!(
                session = %self.id,
                quiet_for = ?self.heard.elapsed(),
                "claude has produced nothing for a long time; marking the turn stalled and leaving it alone"
            );
        }
    }

    /// Keep `self.idle_since` synchronized with the driver's live state so the
    /// grace countdown starts the instant the session becomes genuinely idle
    /// and resets whenever any blocking condition appears.
    pub(in super::super) fn refresh_idle_clock(&mut self) {
        if self.retiring || self.is_busy_for_idle() || self.scheduled.has_active(Instant::now()) {
            self.idle_since = None;
            self.idle_guard.on_busy();
        } else if self.idle_since.is_none() && self.runs.resident_idle_override != Some(None) {
            self.idle_since = Some(Instant::now());
        }
    }

    /// Effective post-turn idle grace for this session right now, honoring
    /// `DROPPEN_RESIDENT_IDLE_MS`, live `scope::PREFS`, and `keepPinnedAlive`.
    fn effective_idle_grace(&self) -> Option<Duration> {
        droppen_provider::idle_exit::effective_grace(&self.runs.host.paths, self.runs.resident_idle_override, Source::Claude, &self.id)
    }

    /// Whether any non-async driver state currently blocks idle retirement.
    pub(in super::super) fn is_busy_for_idle(&self) -> bool {
        self.replaying
            || !self.ready
            || self.turn.is_some()
            || !self.queue.is_empty()
            || !self.delivered_ahead.is_empty()
            || self.hold.is_some()
            || self.awaiting_user()
            || !self.background.is_empty()
            || self.awaiting_background
            || self.switch.is_pending()
    }

    /// Next independent timer deadline for `Driver::run`'s `tokio::select!`.
    pub(in super::super) fn next_deadline(&self) -> Option<(tokio::time::Instant, DeadlineKind)> {
        if self.retiring {
            return self.retire_deadline.map(|at| (at, DeadlineKind::RetireEscalate));
        }
        // Scheduled work runs out on its own clock, whatever else the process
        // is busy with, and the row counts it: a wakeup that passes while a
        // background task runs must stop being counted then, not when the
        // task ends. Its expiry only prunes and publishes, so it is safe in
        // any state but a replay, which is still finding out what is scheduled.
        let now = Instant::now();
        if !self.replaying && self.scheduled.has_active(now) {
            return self
                .scheduled
                .next_expiry(now)
                .map(|at| (tokio::time::Instant::from_std(at), DeadlineKind::ScheduledExpiry));
        }
        if self.is_busy_for_idle() {
            return None;
        }
        let since = self.idle_since?;
        self.idle_guard
            .next_deadline(since, self.effective_idle_grace(), self.runs.resident_idle_override)
            .map(|at| (at, DeadlineKind::IdleCheck))
    }

    /// Claude's MCP config file locations checked when excluding MCP children.
    fn mcp_config_files(&self) -> Vec<std::path::PathBuf> {
        let mut files = vec![
            self.runs.mcp_configs_dir.join(format!("claude-{}.json", self.sidecars.id())),
            self.runs.host.paths.home.join(".claude.json"),
        ];
        let roots = crate::claude_roots::ClaudeRoots::of(&self.runs.host.paths);
        files.push(roots.dir(droppen_instance::paths::ClaudeRoot::Managed).join(".claude.json"));
        files.push(roots.dir(droppen_instance::paths::ClaudeRoot::Local).join(".claude.json"));
        if let Some(cwd) = self.cwd.as_deref() {
            files.push(cwd.join(".mcp.json"));
        }
        files
    }

    /// List live non-MCP descendant processes under Claude's PID, or `Err(())`
    /// when the process table cannot be read.
    pub(in super::super) async fn non_mcp_children(&self) -> Result<Vec<children::ChildProcess>, ()> {
        children::list_non_mcp_descendants(&self.runs.process_cache, self.link.claude_pid(), self.mcp_config_files(), &[]).await
    }

    /// List live non-MCP descendant processes under Claude's PID using a
    /// snapshot captured at or after `min_at`.
    pub(in super::super) async fn non_mcp_children_since(&self, min_at: Instant) -> Result<Vec<children::ChildProcess>, ()> {
        children::list_non_mcp_descendants_since(&self.runs.process_cache, self.link.claude_pid(), self.mcp_config_files(), &[], min_at).await
    }

    /// Whether Claude's process currently owns any live non-MCP descendant
    /// process (OS-level fallback protecting silent background work).
    pub(in super::super) async fn has_non_mcp_children(&self) -> bool {
        match self.non_mcp_children().await {
            Ok(list) => !list.is_empty(),
            Err(()) => true,
        }
    }

    /// Retire a resident that has had nothing to do for `resident_idle` (60 s
    /// default, overridable via `DROPPEN_RESIDENT_IDLE_MS`, `0` to disable).
    ///
    /// Never retires while a turn, queue, steered message, rotation hold,
    /// pending question/permission, background task, scheduled task
    /// (`CronCreate`/`/loop`/`ScheduleWakeup`), or non-MCP descendant process
    /// is active. Once every blocking condition clears, the full grace period
    /// runs before graceful retirement (`close_stdin` -> `SIGTERM`, never
    /// `SIGKILL`).
    pub(in super::super) async fn idle_shutdown(&mut self) {
        self.idle_guard.clear_backoff();
        let Some(after) = self.effective_idle_grace() else { return };
        let now = Instant::now();
        self.scheduled.prune_expired(now);
        if self.retiring || self.is_busy_for_idle() || self.scheduled.has_active(now) {
            self.idle_since = None;
            self.idle_guard.clear_child_block();
            return;
        }
        let since = *self.idle_since.get_or_insert_with(Instant::now);
        if since.elapsed() < after {
            return;
        }
        // L12 + R3-D: acquire the shared idle-retirement permit BEFORE running
        // async background/ps probes so a large batch of idle sessions staggers
        // cleanly without a probe storm; dropped immediately if a guard blocks.
        let Some(permit) = self.idle_guard.try_acquire_retire_permit(&self.runs.host, &self.id) else {
            return;
        };
        let minding_bg = self.minding_background().await;
        if minding_bg {
            self.idle_guard.note_async_guard_blocked();
            self.idle_since = Some(Instant::now());
            return;
        }
        let descendants = self.non_mcp_children_since(since).await;
        if !self.idle_guard.check_children(
            descendants,
            droppen_provider::idle_exit::child_block_max_hold(),
            "resident claude",
            &self.id,
            |notice| self.runs.host.record_notice(Source::Claude, &self.id, notice),
        ) {
            self.idle_since = Some(Instant::now());
            return;
        }
        // If a command arrived while awaiting the filesystem/process probes,
        // let the hot resident handle it instead of forcing a cold resume.
        if !self.rx.is_empty() {
            return;
        }
        tracing::info!(session = %self.id, idle_for = ?since.elapsed(), "retiring an idle resident claude");
        self.begin_retire_with_permit(RetireReason::Idle, Some(permit)).await;
    }

    /// Cancel any in-flight background waiter for a boot retirement permit.
    pub(in super::super) fn cancel_boot_retire_waiter(&mut self) {
        if let Some(handle) = self.boot_retire_waiter.take() {
            handle.abort();
        }
    }

    /// Spawn at most one non-blocking waiter on `retire_semaphore` that sends
    /// [`Cmd::BootRetirePermit`] back to this driver once a slot opens (L-c:
    /// zero 100 ms polling and zero repeated directory scans while waiting).
    fn queue_boot_retire_waiter(&mut self) {
        if self.boot_retire_waiter.is_some() {
            return;
        }
        let sem = self.runs.retire_semaphore.clone();
        let tx = self.tx.clone();
        let handle = tokio::spawn(async move {
            if let Ok(permit) = sem.acquire_owned().await {
                let _ = tx.send(Cmd::BootRetirePermit(permit));
            }
        });
        self.boot_retire_waiter = Some(handle.abort_handle());
    }

    /// Begin graceful retirement: close stdin first, then escalate to `SIGTERM`
    /// after `close_grace` if needed (never `SIGKILL`).
    ///
    /// For [`RetireReason::AdoptedArchived`], attempts a non-blocking acquire
    /// on `retire_semaphore`; if all boot slots are busy, queues an async
    /// waiter ([`Cmd::BootRetirePermit`]) without blocking or polling.
    pub(in super::super) async fn begin_retire(&mut self, reason: RetireReason) -> bool {
        if self.retiring {
            return true;
        }
        let permit = if reason == RetireReason::AdoptedArchived {
            match self.runs.retire_semaphore.clone().try_acquire_owned() {
                Ok(permit) => {
                    if !crate::sessions::claude::archive::is_claude_archived(&self.runs.host.paths, &self.id) {
                        return false;
                    }
                    Some(permit)
                }
                Err(_) => {
                    self.queue_boot_retire_waiter();
                    return false;
                }
            }
        } else {
            None
        };
        self.begin_retire_with_permit(reason, permit).await;
        true
    }

    async fn begin_retire_with_permit(&mut self, reason: RetireReason, permit: Option<tokio::sync::OwnedSemaphorePermit>) {
        if self.retiring {
            return;
        }
        tracing::info!(session = %self.id, ?reason, "starting graceful retirement of resident claude");
        // Marked before stdin closes so the exit arriving on `link.recv()` is
        // never treated as a crash and `Cmd::Deliver` parks cleanly (or rejects
        // on archive) instead of enqueuing into a dying driver.
        self.retiring = true;
        self.retire_reason = Some(reason);
        self.retire_permit = permit;
        self.cancel_boot_retire_waiter();
        self.idle_since = None;
        if let Some(alerts) = self.runs.host.alerts.get() {
            alerts.retired(Source::Claude, &self.id);
        }
        self.retire_stage = self.begin_stopping().await;
        self.retire_deadline = Some(tokio::time::Instant::now() + self.stop_grace(self.retire_stage));
    }

    /// The first rung of stopping the process: its stdin closed, or `SIGTERM`
    /// at once when that write fails.
    ///
    /// The ladder — this, then [`Driver::escalate_stop`] after each
    /// [`Driver::stop_grace`] — is the one way this driver stops a process,
    /// whether it is retiring it ([`Driver::on_retire_escalate`]) or replacing
    /// it for new settings ([`Driver::respawn`]). `SIGTERM` comes before any
    /// `SIGKILL` because it is what lets claude end the background tasks it
    /// started in sessions of their own, which a kill of its process group
    /// does not reach.
    pub(in super::super) async fn begin_stopping(&mut self) -> RetireStage {
        if self.link.close_stdin().await.is_ok() {
            RetireStage::StdinClosed
        } else {
            self.link.kill_claude(libc::SIGTERM);
            RetireStage::SigtermSent
        }
    }

    /// How long the process gets at `stage` of being stopped before the next
    /// rung: `close_grace` to exit on its stdin closing, `retire_term_grace`
    /// after a signal.
    pub(in super::super) fn stop_grace(&self, stage: RetireStage) -> Duration {
        match stage {
            RetireStage::StdinClosed => self.runs.close_grace,
            RetireStage::None | RetireStage::SigtermSent | RetireStage::Killed | RetireStage::TimedOut => self.runs.retire_term_grace,
        }
    }

    /// Climb one rung from `stage`, a process that has not exited in its
    /// grace: `SIGTERM` after stdin, then `SIGKILL` after `SIGTERM` when
    /// `may_kill`. The stage reached, or `None` when there is no rung left.
    pub(in super::super) fn escalate_stop(&mut self, stage: RetireStage, may_kill: bool) -> Option<RetireStage> {
        let (signal, name, next) = match stage {
            RetireStage::StdinClosed => (libc::SIGTERM, "SIGTERM", RetireStage::SigtermSent),
            RetireStage::SigtermSent if may_kill => (libc::SIGKILL, "SIGKILL", RetireStage::Killed),
            RetireStage::None | RetireStage::SigtermSent | RetireStage::Killed | RetireStage::TimedOut => return None,
        };
        tracing::warn!(session = %self.id, pid = self.link.claude_pid(), signal = name, ?stage, "claude did not exit in its grace; signalling it");
        self.link.kill_claude(signal);
        Some(next)
    }

    /// Escalate an in-progress graceful retirement when its deadline expires.
    ///
    /// Climbs the stop ladder ([`Driver::escalate_stop`]) from stdin EOF to
    /// `SIGTERM`, and after `retire_term_grace` without exit transitions to
    /// [`RetireStage::TimedOut`]: releases the boot semaphore permit, fails
    /// parked deliveries and archive waiters with a bounded error naming the
    /// wedged PID, and emits an alert — never sends `SIGKILL`, with one
    /// exception. A retirement that applies settings
    /// ([`RetireReason::ApplySettings`]) is a restart somebody asked for and
    /// confirmed, so it ends the way a settings respawn does: `SIGKILL` once
    /// `SIGTERM` has had its grace, and only then the time-out.
    pub(in super::super) fn on_retire_escalate(&mut self) {
        if matches!(self.retire_stage, RetireStage::None | RetireStage::TimedOut) {
            self.retire_deadline = None;
            return;
        }
        let may_kill = self.retire_reason == Some(RetireReason::ApplySettings);
        if let Some(next) = self.escalate_stop(self.retire_stage, may_kill) {
            self.retire_stage = next;
            self.retire_deadline = Some(tokio::time::Instant::now() + self.stop_grace(next));
            return;
        }
        // No rung left: the last signal's grace is over.
        let msg = self.retire_timeout_message();
        tracing::error!(
            session = %self.id,
            pid = self.link.claude_pid(),
            killed = self.retire_stage == RetireStage::Killed,
            "claude has not exited after its last signal during graceful retirement; releasing boot permit and failing parked sends"
        );
        self.retire_stage = RetireStage::TimedOut;
        self.retire_deadline = None;
        // Release the boot semaphore slot so a wedged process never
        // starves other archived residents waiting to retire.
        self.retire_permit = None;
        if let Some(alerts) = self.runs.host.alerts.get() {
            alerts.retire_timeout(self.runs.host.paths.clone(), Source::Claude, self.id.clone(), msg.clone());
        }
        for tx in self.parked_deliveries.drain(..) {
            let _ = tx.send(LandOutcome::Rejected(msg.clone()));
        }
        for tx in self.retire_waiters.drain(..) {
            let _ = tx.send(Err(droppen_provider::ArchiveRefusal::Other(msg.clone())));
        }
    }

    /// What a retirement that has timed out says to everybody still waiting
    /// on it: the pid, and the last signal it did not stop after — `SIGKILL`
    /// for a retirement applying settings, which is the only one that sends
    /// it ([`RetireReason::ApplySettings`]), `SIGTERM` for the others.
    pub(in super::super) fn retire_timeout_message(&self) -> String {
        let pid = self.link.claude_pid();
        let signal = if self.retire_reason == Some(RetireReason::ApplySettings) {
            "SIGKILL"
        } else {
            "SIGTERM"
        };
        format!("Claude session (pid {pid}) did not stop after {signal}; end pid {pid} manually or retry once it exits")
    }

    /// Evaluate an adopted session that was already archived at boot once its
    /// replay (if any) has settled (and again from the watchdog when tasks clear).
    pub(in super::super) async fn check_archived_on_settle(&mut self) {
        self.evaluate_archived_with_permit(None).await;
    }

    /// Handle a boot retirement permit delivered asynchronously once a slot
    /// opened on [`ClaudeCodeRuns::retire_semaphore`].
    pub(in super::super) async fn on_boot_retire_permit(&mut self, permit: tokio::sync::OwnedSemaphorePermit) {
        self.boot_retire_waiter = None;
        self.evaluate_archived_with_permit(Some(permit)).await;
    }

    async fn evaluate_archived_with_permit(&mut self, mut permit: Option<tokio::sync::OwnedSemaphorePermit>) {
        if self.retiring || !crate::sessions::claude::archive::is_claude_archived(&self.runs.host.paths, &self.id) {
            self.cancel_boot_retire_waiter();
            return;
        }
        let now = Instant::now();
        self.scheduled.prune_expired(now);
        if self.minding_background().await || self.scheduled.has_active(now) || self.has_non_mcp_children().await {
            tracing::info!(
                session = %self.id,
                "keeping adopted archived resident alive because background, scheduled, or non-MCP child work is active"
            );
            return;
        }
        if self.turn.is_none()
            && self.pending_turn.is_none()
            && self.queue.is_empty()
            && self.delivered_ahead.is_empty()
            && self.hold.is_none()
            && !self.awaiting_user()
        {
            let acquired = match permit.take() {
                Some(p) => Some(p),
                None => match self.runs.retire_semaphore.clone().try_acquire_owned() {
                    Ok(p) => Some(p),
                    Err(_) => {
                        self.queue_boot_retire_waiter();
                        return;
                    }
                },
            };
            if !crate::sessions::claude::archive::is_claude_archived(&self.runs.host.paths, &self.id) {
                return;
            }
            tracing::info!(session = %self.id, "retiring idle resident of already-archived session");
            self.withdraw_published_run();
            self.begin_retire_with_permit(RetireReason::AdoptedArchived, acquired).await;
            return;
        }
        let _ = self.maybe_retire_stale_archived_with_permit(permit).await;
    }

    /// If this session is archived and stuck holding a turn or pending prompt
    /// (or `pending_turn` from a zero-byte shim) with NO queued/steered/held
    /// messages, whose transcript has been quiet for at least
    /// `stale_archived_after` (10 min default) with no background tasks,
    /// scheduled tasks, or non-MCP children, acquire a boot slot, re-verify
    /// archived status, and only then cancel pending prompts, withdraw the
    /// ghost turn, and retire gracefully.
    pub(in super::super) async fn maybe_retire_stale_archived_with_permit(&mut self, permit: Option<tokio::sync::OwnedSemaphorePermit>) -> bool {
        if self.retiring || !crate::sessions::claude::archive::is_claude_archived(&self.runs.host.paths, &self.id) {
            return false;
        }
        if self.turn.is_none() && self.pending_turn.is_none() && !self.awaiting_user() {
            return false;
        }
        // M6: never drop queued, steered, or held messages as failed runs.
        if !self.queue.is_empty() || !self.delivered_ahead.is_empty() || self.hold.is_some() {
            return false;
        }
        if !self.archived_transcript_stale().await {
            return false;
        }
        let now = Instant::now();
        self.scheduled.prune_expired(now);
        if self.minding_background().await || self.scheduled.has_active(now) || self.has_non_mcp_children().await {
            return false;
        }
        // L1: acquire the boot permit and re-verify the archive marker BEFORE
        // cancelling prompts or dropping the turn, so an unarchive or busy
        // semaphore never leaves the driver out of sync with the CLI.
        let permit = match permit {
            Some(permit) => permit,
            None => match self.runs.retire_semaphore.clone().try_acquire_owned() {
                Ok(permit) => permit,
                Err(_) => {
                    self.queue_boot_retire_waiter();
                    return false;
                }
            },
        };
        if !crate::sessions::claude::archive::is_claude_archived(&self.runs.host.paths, &self.id) {
            return false;
        }
        tracing::warn!(
            session = %self.id,
            threshold = ?self.runs.stale_archived_after,
            "retiring stale archived resident whose transcript has been quiet past threshold"
        );
        self.close_questions(QuestionState::Cancelled, "archived session has been inactive past the stale threshold");
        self.pending_turn = None;
        if let Some(turn) = self.turn.take() {
            if self.published_run().is_some_and(|published| Arc::ptr_eq(&published, &turn.run)) {
                self.withdraw_published_run();
            }
        } else {
            self.withdraw_published_run();
        }
        self.note_progress(None);
        self.set_phase(Phase::Idle);
        self.publish();
        self.begin_retire_with_permit(RetireReason::AdoptedArchived, Some(permit)).await;
        true
    }

    /// Whether this archived session's transcript (or launch time if no
    /// transcript was ever written) has been untouched for at least
    /// `stale_archived_after`.
    async fn archived_transcript_stale(&self) -> bool {
        let threshold = self.runs.stale_archived_after;
        if let Some(path) = crate::sessions::claude::find_claude_session_file_including_archived(&self.runs.host.paths, &self.id).await {
            return tokio::fs::metadata(&path)
                .await
                .ok()
                .and_then(|meta| meta.modified().ok())
                .and_then(|modified| modified.elapsed().ok())
                .is_some_and(|age| age >= threshold);
        }
        self.started_at_wall
            .and_then(|started| started.elapsed().ok())
            .is_some_and(|age| age >= threshold)
    }
}
