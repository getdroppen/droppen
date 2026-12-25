//! Core resident driver event loop, stdout dispatch, `init` and adoption, and exits.

mod lifecycle;
mod recovery;
mod state;

use super::*;

impl Driver {
    pub(super) async fn run(mut self) {
        let mut watchdog = tokio::time::interval(self.runs.host.watchdog_interval);
        watchdog.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        watchdog.tick().await; // the first tick is immediate
        let mut policy_rx = droppen_provider::idle_exit::subscribe();

        // The message a fresh spawn was born holding goes in before anything is
        // heard: claude says nothing — not even `init` — until it has read a
        // first message (see `pump`), so an event-driven first delivery would
        // wait for ever on the event this delivery unlocks. A no-op for an
        // attached driver, whose replay gate holds until history has caught up.
        self.pump().await;
        // Steered messages inherited from the last server are watched for
        // folds like any others, from here on.
        self.arm_absorb();

        // An archived session adopted with zero replay bytes (`link.total() == 0`)
        // never runs `settle_replay`, so evaluate its archived retirement right away.
        if !self.replaying && self.archived_at_attach {
            self.check_archived_on_settle().await;
        }

        loop {
            self.refresh_idle_clock();
            let next_deadline = self.next_deadline();
            let deadline_sleep = async {
                match next_deadline {
                    Some((at, kind)) => {
                        tokio::time::sleep_until(at).await;
                        kind
                    }
                    None => std::future::pending().await,
                }
            };
            tokio::pin!(deadline_sleep);
            // The two receivers are borrowed by hand: `select!` needs disjoint
            // borrows, and a method on `self` would take the whole of it.
            // `biased;` ensures ready CLI output and incoming commands (such as
            // a new `Deliver` arriving right at the idle boundary) are handled
            // before an idle-shutdown deadline fires.
            let wake = {
                let Driver { link, rx, .. } = &mut self;
                tokio::select! {
                    biased;
                    output = link.recv() => Wake::Output(output),
                    command = rx.recv() => Wake::Command(command),
                    _ = watchdog.tick() => Wake::Tick,
                    Ok(()) = policy_rx.changed() => Wake::PolicyChanged,
                    kind = &mut deadline_sleep => Wake::Deadline(kind),
                }
            };
            match wake {
                Wake::Output(Some(Output::Line(line))) => {
                    // Recorded before it is acted on, and whether or not it is
                    // history: a recording is what claude *said*, in order, and
                    // the replay flag is the one thing a reader cannot work out
                    // for itself afterwards.
                    if self.replaying {
                        self.replay(&line).await;
                        self.settle_replay().await;
                    } else {
                        self.on_line(&line).await;
                    }
                }
                Wake::Output(Some(Output::Gap { from, to })) => {
                    // Lost output is not lost work: the transcript is the record
                    // and the feed reads it directly. What it does mean is that
                    // a `result` may have been in the gap, so the turn is left
                    // for the process' own exit or the user's Stop to end.
                    tracing::warn!(session = %self.id, from, to, "the session shim's replay buffer overflowed");
                    self.touch();
                    // It may also have held the process' latest word on its
                    // permission mode, which is not taken until it speaks again.
                    self.switch.lost_output();
                    if self.replaying {
                        // A gap in the *history* is the one thing that can leave
                        // the reconstruction genuinely uncertain, so it is
                        // resolved the safe way: something was lost, and what it
                        // was may have been a turn. The journal's mark is taken
                        // rather than left pending, because whatever it said is
                        // already covered by that, and leaving it would let it
                        // re-open a turn the lines after the gap had ended.
                        self.cross_turn_mark();
                        self.replay_open = true;
                        self.replay_gapped = true;
                        self.settle_replay().await;
                    }
                }
                Wake::Output(Some(Output::Oversized { bytes, .. })) => {
                    tracing::warn!(session = %self.id, bytes, "the session shim skipped an oversized stdout line");
                    self.touch();
                    if self.replaying {
                        self.settle_replay().await;
                    }
                }
                Wake::Output(None) => {
                    // A credential refused hard enough to end the process is
                    // written down first; the ladder below is unchanged by it.
                    self.note_exit_limit().await;
                    // The link is gone. Either a replacement takes its place and
                    // the session goes on, or there is nothing left to run.
                    if self.recover().await {
                        continue;
                    }
                    break;
                }
                Wake::Command(Some(command)) => self.on_command(command).await,
                // Every sender is gone, which cannot happen while the map holds
                // one; treat it as a shutdown rather than spinning on it.
                Wake::Command(None) => break,
                Wake::Tick => self.watchdog().await,
                Wake::PolicyChanged => {
                    // Settings or pin state changed; loop recomputes
                    // `next_deadline()` without resetting `idle_since`.
                }
                Wake::Deadline(DeadlineKind::IdleCheck) => self.idle_shutdown().await,
                Wake::Deadline(DeadlineKind::RetireEscalate) => self.on_retire_escalate(),
                Wake::Deadline(DeadlineKind::ScheduledExpiry) => {
                    // Prune expired crons/wakeups; the next loop iteration's
                    // `refresh_idle_clock()` starts the full grace period once
                    // nothing scheduled remains active. And say so: the row's
                    // count would otherwise go on naming work that has ended.
                    self.scheduled.prune_expired(Instant::now());
                    self.publish();
                }
            }
        }
        self.finish().await;
    }

    // -------------------------------------------------------------- stdout

    /// Dispatch one line of claude's stdout.
    ///
    /// Tolerant by policy: an unparseable line is logged and stepped over,
    /// never treated as an error and never allowed to end a turn. The stream is
    /// versioned by a CLI that adds types and fields between patch releases,
    /// and a parser that refused what it did not recognise would turn each of
    /// those into a session that silently stops answering.
    pub(super) async fn on_line(&mut self, line: &str) {
        self.touch();
        // Parsed once for both of its readers. The draft keeps the count of a
        // think in flight, which the transcript will never say, and `classify`
        // decides what the driver does about the line; neither is a reason to
        // read a large tool result twice.
        let value = serde_json::from_str::<Value>(line).ok();
        if let Some(value) = &value {
            self.draft.observe(value);
        }
        match value.as_ref().map_or(Event::Unparseable, classify_value) {
            Event::Init {
                session,
                model,
                permission_mode,
            } => {
                self.switch.note_version(value.as_ref().and_then(init_version));
                self.note_cli_permission(permission_mode.clone());
                self.canonicalize_model(model);
                self.on_init(session.as_deref()).await;
                if let Some(mode) = permission_mode {
                    self.on_mode_report(&mode).await;
                }
            }
            Event::PermissionMode { mode } => {
                self.note_cli_permission(Some(mode.clone()));
                self.on_mode_report(&mode).await;
            }
            Event::Result {
                is_error,
                subtype,
                detail,
                api_status,
                answered,
            } => self.on_result(is_error, &subtype, detail.as_deref(), api_status, answered).await,
            // Recorded and nothing else: the turn it precedes runs, or fails,
            // exactly as it would have. The refusal's windows are a reading
            // like any other.
            Event::RateLimit { info } => {
                self.note_usage(&info).await;
                self.note_rate_limit(&info).await
            }
            Event::UsageReading { info } => self.note_usage(&info).await,
            // Acknowledged but not trusted: the CLI answers `success` to
            // requests it then ignores, so the ladder is timed from when the
            // request was *sent* and the turn's own `result` is the only proof
            // an interrupt landed. A permission switch reads its answer, and
            // still waits for the report after it.
            Event::ControlResponse => {
                let response = value.as_ref().map(|value| &value["response"]);
                let field = |name: &str| response.and_then(|response| response[name].as_str()).unwrap_or("-");
                tracing::debug!(
                    session = %self.id,
                    request = field("request_id"),
                    subtype = field("subtype"),
                    bytes = line.len(),
                    "claude answered a control request"
                );
                if let Some(answer) = value.as_ref().and_then(ControlAnswer::parse) {
                    self.on_control_answer(&answer).await;
                }
            }
            Event::BackgroundTasks { tasks } => {
                let changed = self.background.snapshot(tasks);
                self.after_background(changed).await;
            }
            Event::TaskStarted { task } => {
                let changed = self.background.observe(task);
                self.after_background(changed).await;
            }
            // Straight to the mirror rather than through `after_background`: the
            // list has not moved, so there is nothing to log and nothing parked
            // on it to wake — and these arrive every few seconds per task, which
            // is a rate worth keeping off both. `publish` writes the shared
            // struct readers already poll, so the cost is one lock.
            Event::TaskProgress { progress } => {
                if self.background.progress(progress) {
                    self.publish();
                }
            }
            Event::TaskFinished { id } => {
                let changed = self.background.remove(&id);
                self.after_background(changed).await;
            }
            Event::Speech => {
                // The result claude built from an answer comes back as a `user`
                // line: the question or permission it answers is over, by whatever path.
                if self.awaiting_user() {
                    let answered = answered_in(line);
                    let settled: Vec<String> = self
                        .asked
                        .iter()
                        .filter(|question| question.tool_use_id.as_ref().is_some_and(|id| answered.contains(id)))
                        .map(|question| question.request_id.clone())
                        .collect();
                    for request_id in settled {
                        self.withdraw(&request_id, QuestionState::Cancelled, "claude has a result for it");
                    }
                    let settled_perms: Vec<String> = self
                        .pending_permissions
                        .iter()
                        .filter(|perm| perm.tool_use_id.as_ref().is_some_and(|id| answered.contains(id)))
                        .map(|perm| perm.request_id.clone())
                        .collect();
                    for request_id in settled_perms {
                        self.withdraw_permission(&request_id, "claude has a result for it");
                    }
                }
                self.on_speech();
                if let Some(value) = &value {
                    let now = Instant::now();
                    let before = self.scheduled.active_count(now);
                    self.scheduled.observe(value);
                    // On the row as soon as it changes: it is what an
                    // "apply now" would end, and the button asks about it.
                    if self.scheduled.active_count(now) != before {
                        self.publish();
                    }
                }
            }
            Event::Permission(request) => {
                if request.is_question() {
                    self.ask(&request);
                } else {
                    self.ask_permission(&request);
                }
            }
            Event::ControlRequest { request_id } => self.decline_request(request_id).await,
            Event::ControlCancel { request_id } => {
                self.withdraw(&request_id, QuestionState::Cancelled, "claude withdrew it");
                self.withdraw_permission(&request_id, "claude withdrew it");
            }
            Event::Unparseable => tracing::debug!(session = %self.id, bytes = line.len(), "claude wrote a line that is not JSON"),
            // Everything else — a subagent's forwarded stream, stream_event, the
            // other system subtypes, and whatever the next CLI release invents —
            // is in the transcript the feed renders, or will be. A think the
            // session's own thread is in the middle of went to the draft above;
            // the only job left here is the `touch`, which is what the stall
            // watchdog reads.
            Event::Housekeeping | Event::Other => {}
        }
    }

    /// What claude is minding in the background has changed; say so.
    ///
    /// The only thing that *acts* on it is a settings change that has been parked
    /// waiting for the tasks to end, which is why the pump is only woken when the
    /// map empties. Everything else about a background task is claude's business:
    /// remote-hand neither starts nor ends them, it just declines to pull the
    /// process out from under one — and now describes them while they run.
    ///
    /// `changed` covers a description arriving for a task already known as well
    /// as the list itself moving, because both change what a row should say; a
    /// snapshot that repeats what was already published publishes nothing.
    pub(super) async fn after_background(&mut self, changed: bool) {
        if !changed {
            return;
        }
        tracing::debug!(session = %self.id, tasks = self.background.len(), "claude's background task list changed");
        self.publish();
        if self.background.is_empty() && self.awaiting_background {
            self.pump().await;
        }
    }

    /// `system:init`: the process is listening, and it has named the session.
    ///
    /// The id in this line is authoritative. remote-hand asks for one with
    /// `--resume` or `--session-id`, but which id the CLI actually writes under
    /// is its decision — a resume it cannot satisfy in place is answered by
    /// forking into a new one — and following the wrong file means the user
    /// watches a session that has quietly stopped replying. Note that `init` is
    /// *not* the first line: hook events precede it, so it is matched on rather
    /// than waited for positionally.
    /// Learn the model name `init` reports, *beside* the one the spawn asked for.
    ///
    /// The spawn may have said `haiku` and the process answers as
    /// `claude-haiku-4-5-…`: same model, two names, and a send may carry either
    /// — the composer's own choice, or the name it read back out of the
    /// transcript. So both are kept and [`Fingerprint::satisfied_by`] compares
    /// against both.
    ///
    /// It used to *replace* the alias, which quietly made a resident stop being
    /// one: every send still saying `fable` then read as a settings change, so
    /// the process was restarted — taking its background work with it — and
    /// anything queued behind the message that caused it was failed outright,
    /// having no environment of its own to be respawned for. Eight turns and
    /// eight respawns in the flight recording that found it.
    ///
    /// Written back to the journal as well as held here, so the next server
    /// starts out knowing both names rather than re-learning the second one at
    /// the cost of a restart. One rewrite, once per process — unless the model
    /// is switched inside the process.
    ///
    /// `init` opens every turn and names the model in force for it (claude
    /// 2.1.312), so a `/model` sent as a message is answered here at the next
    /// turn. That includes a switch back to the name the spawn asked for: the
    /// answer replaces the one before, or the process would go on being
    /// described by a model it no longer runs.
    ///
    /// A model name is not on its own a fingerprint, so an *unknown* live is
    /// left unknown: filling in the one field this line carries and defaulting
    /// the other five — the account above all — is precisely the guess that
    /// [`Fingerprint::accepted_by`] exists to refuse.
    /// Backfill any missing fields on the session's persisted composer row from
    /// this resident's live `Fingerprint` (upgrade compatibility for sessions
    /// created before `composer_prefs` recorded `model` and `effort`).
    ///
    /// Strictly additive on the store side: existing stored fields are never
    /// overwritten, and dangerous permissions are ignored.
    pub(super) fn backfill_live_picks(&self) {
        let Some(live) = self.live.as_ref() else {
            return;
        };
        let Some(picks) = self.runs.host.picks.get() else {
            return;
        };
        // Only backfill settings the user/caller explicitly chose on the
        // command line (`live.model`, `live.effort`, safe `live.permission`).
        // Never backfill `live.resolved`: a session launched without `--model`
        // relies on its account's `ANTHROPIC_MODEL` or the CLI default, and
        // pinning `resolved` would pass the old account's model after rotation.
        let model = live.model.as_deref();
        let effort = live.effort.as_deref();
        let permission = if live.chat { None } else { live.permission.as_deref() };
        if model.is_none() && effort.is_none() && permission.is_none() {
            return;
        }
        picks.observe_live_settings(
            Source::Claude,
            &self.id,
            droppen_provider::models::ModelRule::NAMED,
            model,
            effort,
            permission,
        );
    }

    ///
    /// Naming a model and switching to one are two things: a name the same as
    /// the one the process runs under is no switch, `/model` in flight or not,
    /// but it is written down once as the CLI's own word for its model, which
    /// is what a new session's start reports
    /// ([`crate::models::ClaudeModels`]'s `started_on`).
    pub(super) fn canonicalize_model(&mut self, model: Option<String>) {
        let Some(model) = model else { return };
        // If a previous `/model` turn finished without an explicit confirmation
        // string and was awaiting the next turn's `system:init`, consume that
        // window here regardless of whether the model actually changed.
        let awaiting_slash = self.pending_slash_model.as_ref().is_some_and(|pending| pending.awaiting_init);
        if awaiting_slash && !self.replaying && self.ready {
            let pending = self.pending_slash_model.take();
            let (switched, named) = {
                let Some(live) = self.live.as_mut() else { return };
                if live.running_name() == Some(model.as_str()) {
                    // No switch; the CLI's own word for the name, though.
                    let named = live.resolved.is_none();
                    live.resolved.get_or_insert(model.clone());
                    (false, named)
                } else {
                    live.model = Some(model.clone());
                    live.resolved = Some(model.clone());
                    (true, false)
                }
            };
            if switched && pending.is_some() {
                if let Some(picks) = self.runs.host.picks.get() {
                    picks.model_switched(Source::Claude, &self.id, &model);
                }
                self.publish();
                self.note_fingerprint();
            } else if named {
                // Written down where a start reads it (`started_on`).
                self.publish();
                self.note_fingerprint();
            }
            return;
        }

        let has_in_flight_slash = !self.replaying && self.ready && self.pending_slash_model.is_some();
        let switched_model = {
            let Some(live) = self.live.as_mut() else { return };
            if live.running_name() == Some(model.as_str()) {
                // Not a switch, whatever `/model` is in flight: the model the
                // process was asked for, in the CLI's own word, which is what
                // a new session's start reports (`started_on`). Written down
                // once; a `/model` waits for the `init` that names its model.
                if live.resolved.is_some() {
                    return;
                }
                live.resolved = Some(model);
                None
            } else {
                tracing::debug!(session = %self.id, asked = ?live.model, answered = %model, "claude named the model it is running");
                // Only treat a post-ready `system:init` model change as a persisted
                // `/model` switch when a `/model` command was actually sent: a
                // spontaneous CLI model change (e.g. default-tier fallback) updates
                // `live.resolved` without pinning an explicit `--model` override.
                if has_in_flight_slash {
                    live.model = Some(model.clone());
                    live.resolved = Some(model.clone());
                    Some(model)
                } else {
                    live.resolved = Some(model);
                    None
                }
            }
        };
        if let Some(model) = switched_model {
            self.pending_slash_model = None;
            if let Some(picks) = self.runs.host.picks.get() {
                picks.model_switched(Source::Claude, &self.id, &model);
            }
        }
        // On the mirror too, and now: a process asked for no model (an
        // account's `ANTHROPIC_MODEL` chose it) is named here and nowhere
        // else, and the feed reads the session's window off this name.
        self.publish();
        self.note_fingerprint();
    }

    /// Act on a `system:init`: follow the id it names, and unblock the pump.
    ///
    /// # An `init` in the middle of a session's life
    ///
    /// Not an anomaly, and not only a background task's doing: a message
    /// buffered in claude's stdin — every steered one — is answered with a
    /// fresh `system:init` of its own before its assistant lines, verified
    /// against claude 2.1.231. So this runs again, mid-life, once per steered
    /// message, and must do nothing: the id is the same, so `adopt` is not
    /// reached; the model is the same, so `canonicalize_model` is a no-op; and
    /// `ready` is already true, so the pump below — which would open a *second*
    /// turn for a message this driver has already opened one for — is skipped.
    /// That gate is load-bearing, not defensive.
    pub(super) async fn on_init(&mut self, session: Option<&str>) {
        if let Some(id) = session {
            if id != self.id {
                self.adopt(id).await;
            }
        }
        // …with the one exception that makes steering safe: an `init` while a
        // *provisional* turn is open is claude saying it started a turn of its
        // own for the message it was handed, which is the proof that turn was
        // waiting for. Nothing else in the stream can say it — background
        // chatter and tool progress go on whether a turn is running or not, so
        // "claude said something" is not evidence and this deliberately is.
        if let Some(turn) = self.turn.as_mut().filter(|turn| turn.provisional) {
            turn.provisional = false;
            let at = turn.at;
            tracing::debug!(session = %self.id, "claude opened a turn of its own for the steered message");
            // Only now is there a turn a restart could reconstruct: see
            // [`Driver::start_delivered_turn`] for why a provisional one is
            // kept out of the journal.
            self.note_progress(Some(at));
        }
        if !self.ready {
            if self.idle_guard.needs_startup_capture() && !self.replaying {
                let captured = children::capture_startup_children(&self.runs.process_cache, self.link.claude_pid()).await;
                self.idle_guard.record_startup_children(captured);
            }
            self.ready = true;
            // A process that got this far started successfully, whatever it took
            // to get here: the recovery ladder is about resumes that *cannot*
            // start, so reaching `init` puts it back on its first rung and ends
            // the episode. The breaker's window is not reset — a session that
            // dies after init four times in five minutes is still a session in
            // a crash loop.
            self.rung = 0;
            self.recovering = false;
            self.pump().await;
        }
    }

    /// Follow claude to the session id it chose instead.
    ///
    /// Everything keyed by the id moves together, and the claim is re-taken
    /// before the old one is dropped so the session is never momentarily
    /// unowned. The account binding is deliberately *not* moved: it lives in a
    /// store this task holds no handle on, and a resume that forked has a
    /// bigger problem than its billing record — the recovery ladder that owns
    /// that case is the next phase's.
    pub(super) async fn adopt(&mut self, id: &str) {
        tracing::warn!(session = %self.id, adopted = %id, "claude answered under a different session id; following it");
        // The recording keeps the name it was opened under — one file per
        // session, whatever the CLI renames it to — so this line is the only
        // thing that says the transcript being followed from here on is a
        // different file.
        let claim = match self.lease.claim_other(Source::Claude, id) {
            Ok(claim) => Some(claim),
            Err(error) => {
                // Losing the claim degrades a cross-instance guarantee for a
                // process that is already running, which is not worth killing a
                // live session over.
                let busy = matches!(error, ClaimError::Busy { .. });
                tracing::warn!(session = %id, busy = ?busy, "cannot claim the session claude adopted");
                None
            }
        };
        {
            let mut residents = self.runs.residents.lock().expect("residents poisoned");
            if let Some(handle) = residents.remove(&self.id) {
                residents.insert(id.to_string(), handle);
            }
        }
        self.runs.host.rename_run(Source::Claude, &self.id, id);
        self.runs.host.journal.repoint(&self.record, id);
        // The page following the old id would otherwise show a think in
        // flight for ever; the one following the new id sees the rest of it.
        self.draft.retarget(self.runs.draft_channel(id));
        if let Err(error) = crate::sessions::claude::ClaudeCodeSessions.record_owned(&self.runs.host.paths, id).await {
            tracing::error!(session = %id, %error, "cannot record the adopted claude session as ours; it will list as external");
        }
        // Carry the account binding over to the adopted/forked session id so
        // subsequent turns and restarts keep the same billing account.
        if let Some(account) = self.live.as_ref().and_then(|fp| fp.account.as_deref()) {
            if let Err(error) = self
                .runs
                .host
                .accounts
                .bind_session_account(id, Some(account), AccountProvider::Claude)
                .await
            {
                tracing::warn!(session = %id, account, %error, "cannot migrate account binding to adopted claude session");
            }
        }
        #[cfg(test)]
        let old = self.id.clone();
        self.finish_adopt_mcp(id, claim);
        #[cfg(test)]
        {
            self.runs.host.step("adopted: the new id", Source::Claude, Some(id));
            self.runs.host.step("adopted: the old id", Source::Claude, Some(&old));
        }
    }

    // --------------------------------------------------------------- exits

    /// The process is gone; say what that means for the turn it was running.
    ///
    /// The distinction here is the point of the whole module: a resident that
    /// dies between messages costs nothing and is cleaned up in silence, while
    /// one that dies *during* a turn has lost work somebody is waiting for and
    /// owes them the reason. The reason outlives the process because the shim
    /// wrote it down first — the tombstone and the stderr tail are already on
    /// disk by the time `recv` returns `None`.
    pub(super) async fn finish(mut self) {
        #[cfg(any(test, feature = "test-support"))]
        if let Some((entered, release)) = self.runs.take_finish_entry_pause() {
            let _ = entered.send(());
            let _ = release.await;
        }
        // Keep `self.rx` OPEN until after `self.lease` is released and our
        // `residents` entry is removed so any concurrent `Deliver` arriving
        // during `finish()` queues into `self.rx` and waits for cleanup rather
        // than hitting `ClaimError::Busy` against our still-held lease (M2).
        // Belt and braces: every path here but one comes through
        // [`Driver::recover`], which has already done this. The exception is a
        // driver whose inbox closed, and a message reported as undelivered is
        // the right answer for that too. The same for the questions.
        self.requeue_delivered();
        self.close_questions(QuestionState::Expired, "the process that asked it is gone");
        self.draft.end();
        let gave_up = self.fatal.is_some();
        let detailed = match self.fatal.take() {
            Some(fatal) => fatal,
            None => self.death_reason(),
        };
        let reason = detailed.lines().next().unwrap_or_default().to_string();
        // The tombstone and the stderr tail, whole: this is the last line of the
        // recording and the only one that can say why a session stopped. The
        // recorder itself lives until the end of this function, so the transcript
        // tailer gets a final sweep after it.

        if let Some(turn) = self.turn.take() {
            let interrupted = turn.ladder.is_some();
            tracing::warn!(session = %self.id, %reason, interrupted, "a resident claude died with a turn in flight");
            let error = if interrupted {
                "interrupted from Droppen".to_string()
            } else {
                detailed.clone()
            };
            self.close_turn(&turn, InjectionRunState::Failed, Some(error));
        } else {
            tracing::info!(session = %self.id, %reason, queued = self.queue.len(), "a resident claude ended");
            if self.retiring && self.queue.is_empty() {
                // Intentional retirement: withdraw any leftover published run
                // rather than failing it, and ensure status receipts know this
                // was a clean retirement (not an unexpected exit).
                self.withdraw_published_run();
                if let Some(alerts) = self.runs.host.alerts.get() {
                    alerts.retired(Source::Claude, &self.id);
                }
            } else if self.queue.is_empty() {
                // A resident that died before its replay could say what it was in
                // the middle of leaves the run adoption published and no turn to
                // close it with. It is closed here instead, and only when nothing is
                // queued: the block below opens a run of its own for those, and two
                // failures for one death is one notification too many.
                if let Some(run) = self.published_run() {
                    let turn = Turn {
                        run,
                        at: 0,
                        seq: self.seq,
                        ladder: None,
                        provisional: false,
                        rotation_attempt: 0,
                    };
                    self.close_turn(&turn, InjectionRunState::Failed, Some(detailed.clone()));
                } else if gave_up {
                    // A verdict like the breaker's arrives with no turn to carry
                    // it — the turn died rungs ago — and it must not evaporate:
                    // this is the one line telling the user their session is not
                    // coming back on its own. A run is opened for the purpose.
                    let turn = Turn {
                        run: self.open_turn(),
                        at: self.link.at(),
                        seq: self.seq,
                        ladder: None,
                        provisional: false,
                        rotation_attempt: 0,
                    };
                    self.close_turn(&turn, InjectionRunState::Failed, Some(detailed.clone()));
                }
            }
        }

        // The queue only reaches here once [`Driver::recover`] has run out of
        // ways to give it a session to arrive in. Saying so is the last thing
        // this driver can usefully do: the messages are gone, and the person who
        // sent them has to hear it from somewhere.
        if !self.queue.is_empty() {
            let dropped = self.queue.len();
            for pending in &self.queue {
                self.receipt(pending, ReceiptStatus::Failed);
            }
            self.queue.clear();
            self.background.clear();
            self.set_awaiting(false);
            self.publish();
            let turn = Turn {
                run: self.open_turn(),
                at: self.link.at(),
                seq: self.seq,
                ladder: None,
                provisional: false,
                rotation_attempt: 0,
            };
            self.close_turn(
                &turn,
                InjectionRunState::Failed,
                Some(format!("{detailed}\n{dropped} queued message(s) were not delivered")),
            );
        } else {
            // The process is dead and will not recover; clear any leftover
            // mirror state (e.g. startup phase or background tasks) before
            // releasing the journal and session lease so callers inspecting
            // resident state during teardown never observe stale busy flags.
            self.background.clear();
            self.set_awaiting(false);
            self.set_phase(Phase::Idle);
            self.publish();
        }

        self.cancel_boot_retire_waiter();
        self.runs.host.journal.remove(&self.record);
        // M2: release the session lease BEFORE removing `residents` and closing
        // `self.rx`! While `residents` still points at our open `rx`, any
        // concurrent `post_to_existing` parks its `Deliver` inside `rx` rather
        // than attempting `start_resident` -> `permit.claim`. Once `lease` is
        // gone, removing `residents` and closing+draining `rx` unblocks both
        // parked and newly arriving senders with zero `ClaimError::Busy` window.
        self.lease.release();
        #[cfg(any(test, feature = "test-support"))]
        if let Some((entered, release)) = self.runs.take_finish_pause() {
            let _ = entered.send(());
            let _ = release.await;
        }
        // Its own entry, and only if it is still its own: `adopt` may have moved
        // the key, and a racing send may already have put a replacement there.
        {
            let mut residents = self.runs.residents.lock().expect("residents poisoned");
            if residents.get(&self.id).is_some_and(|handle| handle.tx.same_channel(&self.tx)) {
                residents.remove(&self.id);
            }
            self.rx.close();
        }
        let mut archive_requested = self.retire_reason == Some(RetireReason::Archive);
        while let Ok(cmd) = self.rx.try_recv() {
            match cmd {
                Cmd::Deliver { recorded, .. } => self.parked_deliveries.push(recorded),
                Cmd::Retire { reason, ack, done } => {
                    if let Some(tx) = ack {
                        if tx.send(Ok(())).is_err() {
                            #[cfg(any(test, feature = "test-support"))]
                            self.runs.note_retire_dropped_closed();
                            continue;
                        }
                    }
                    if reason == RetireReason::Archive {
                        archive_requested = true;
                    }
                    if let Some(tx) = done {
                        self.retire_waiters.push(tx);
                    }
                }
                // An apply that came in behind the one retiring the process —
                // a second click — gets the answer the first does, not one
                // that depends on whether it was read before the exit was.
                Cmd::ApplySettings { reply } => {
                    let outcome = if !self.retiring {
                        droppen_provider::ApplyOutcome::NotNeeded
                    } else if archive_requested || self.retire_reason == Some(RetireReason::AdoptedArchived) {
                        droppen_provider::ApplyOutcome::Refused("the session is being archived".to_string())
                    } else {
                        droppen_provider::ApplyOutcome::Retired
                    };
                    let _ = reply.send(outcome);
                }
                _ => {}
            }
        }
        // N5(a): if archiving with recorded non-MCP children, re-snapshot the
        // process table now that Claude has exited, send SIGTERM ONLY to
        // entries matching exact `(pid, pgid == claude_pid, command)` (never
        // SIGKILL), wait briefly for them to stop, and report exact terminated
        // vs surviving lists using basename-only labels (N4).
        if archive_requested && !self.retire_child_targets.is_empty() {
            let outcome = children::terminate_verified_children(
                &self.runs.process_cache,
                self.retire_claude_pid,
                &self.retire_child_targets,
                children::CHILD_TERM_GRACE,
                |pid| {
                    // SAFETY: `pid` was verified against `(pid, pgid == claude_pid, command)`
                    // on a fresh process snapshot right before signalling.
                    unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
                },
            )
            .await;
            if !outcome.terminated.is_empty() || !outcome.surviving.is_empty() {
                tracing::info!(
                    session = %self.id,
                    terminated = %outcome.terminated.join("; "),
                    surviving = %outcome.surviving.join("; "),
                    "completed post-exit non-MCP child cleanup on archive"
                );
            }
            self.retire_cleanup.terminated_children = outcome.terminated;
            self.retire_cleanup.surviving_children = outcome.surviving;
            self.retire_child_targets.clear();
        }
        // Release boot semaphore slot and unblock retire waiters + parked
        // deliveries ONLY after `journal`, `lease`, and `residents` are gone.
        self.retire_permit = None;
        let cleanup = self.retire_cleanup.clone();
        for tx in self.retire_waiters.drain(..) {
            let _ = tx.send(Ok(cleanup.clone()));
        }
        if archive_requested {
            for tx in self.parked_deliveries.drain(..) {
                let _ = tx.send(LandOutcome::Rejected(
                    "Claude session is being archived; unarchive it before sending a message".to_string(),
                ));
            }
        } else {
            self.parked_deliveries.clear();
        }
        #[cfg(test)]
        self.runs.host.step("resident ended", Source::Claude, Some(&self.id));
        let _ = std::fs::remove_file(self.sidecars.exit());
        let _ = std::fs::remove_file(self.sidecars.stderr());
        self.cleanup_mcp_on_finish();
    }
}
