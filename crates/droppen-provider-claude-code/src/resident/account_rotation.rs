//! Account rotation, hold management, and ahead-of-limit switching.

use droppen_provider::rotation::{
    build_hold_decision, build_switch_decision, evaluate_hold, AheadSwitch, Choice, Hold, HoldCheck, LimitHit, RotationScope, SwitchPlan,
};

use super::*;

impl Driver {
    // ------------------------------------------------------------ rotation

    /// A limit ended this session's own turn: move the session, or hold its
    /// queue. Phase 2 of account rotation; see [`rotation`] for the rules.
    ///
    /// `switches` is how many times the chain the failed turn belongs to has
    /// already been moved, which is what the cap counts.
    ///
    /// `true` when the queue has been taken care of — a switch is under way, or
    /// the queue is held — and the caller must not pump. `false` hands the
    /// session back to the ordinary pump, which is right for everything that is
    /// not a new decision: a limit that does not trigger one, a session on no
    /// account or on one outside the pool, a switch already on its way, a
    /// queue already held against this very account.
    pub(super) async fn rotate_after_limit(&mut self, verdict: &Verdict, switches: u8) -> bool {
        let Some(live) = self.live.clone() else { return false };
        let Some(from_id) = live.account.clone() else { return false };
        if self
            .runs
            .host
            .accounts
            .get(&from_id)
            .await
            .is_some_and(|a| a.kind == droppen_accounts::store::AccountKind::Local)
        {
            return false;
        }
        // Already holding against this account: the same limit again — a
        // steered message, or a turn claude opened by itself, refused by the
        // account the queue is held for. Not a new decision, not a new row,
        // not a second notification; only a later reset time is worth keeping.
        if let Some(hold) = self.hold.as_ref().filter(|hold| hold.account == from_id) {
            if verdict.until_ms.is_some_and(|until| hold.until_ms.is_none_or(|held| until > held)) {
                let mut hold = hold.clone();
                hold.until_ms = verdict.until_ms;
                self.set_hold(Some(hold));
            }
            return false;
        }
        // Already moving: the head of the queue is a continuation for another
        // account, parked behind background work. What failed is claude, still
        // on the old account, answering one of those tasks with the model that
        // ran out — the same limit, not a new decision.
        if self
            .queue
            .front()
            .is_some_and(|next| next.continuation.is_some() && next.fingerprint.account != live.account)
        {
            return false;
        }
        let family = ClaudeCodeLogin.model_family(live.resolved.as_deref().or(live.model.as_deref()));
        let scope = RotationScope {
            host: &self.runs.host,
            provider: AccountProvider::Claude,
            session_id: &self.id,
            from_id: &from_id,
            family,
        };
        let Some((from, hit, choice)) = scope.plan_after_limit(verdict, switches, rest::now_ms()).await else {
            return false;
        };
        let outcome = match choice {
            Choice::Switch(to) => match self.switch_account(&live, &from, &to, &hit, switches).await {
                Ok(()) => return true,
                Err(error) => {
                    tracing::warn!(
                        session = %self.id,
                        from = %from.id,
                        to = %to.id,
                        %error,
                        "cannot move this session to the next account; holding its queue instead"
                    );
                    RotationOutcome::NoCandidate
                }
            },
            Choice::Nowhere(outcome) => outcome,
        };
        self.hold_after_limit(from, &hit, switches, outcome).await;
        true
    }

    /// Move this session from `from` to `to` and continue it there.
    ///
    /// In order: a recipe for `to` (the failed process' own, retargeted), the
    /// binding, every queued message pointed at `to`, the decision written down
    /// and announced, and a continuation at the head of the queue. The
    /// continuation needs a process `to` bills, so the fingerprint mismatch
    /// retires the old one and `--resume`s the conversation under `to` —
    /// straight away for a limit that covers every model, or once claude's
    /// background work is done for one that covers a single family.
    ///
    /// Nothing is bound until the recipe exists, so a failure before that leaves
    /// the session where it was.
    async fn switch_account(
        &mut self,
        live: &Fingerprint,
        from: &AccountRef,
        to: &AccountRef,
        hit: &LimitHit,
        switches: u8,
    ) -> Result<(), InjectError> {
        let recipe = match self.recipe.clone() {
            Some(base) => self.runs.retarget_recipe(&self.id, &base, &from.id, &to.id).await?,
            None => {
                let cwd = self.journalled_cwd();
                self.runs.recipe_from_settings(&self.id, live, cwd.as_deref(), &to.id).await?
            }
        };
        self.runs
            .host
            .accounts
            .bind_session_account(&self.id, Some(&to.id), AccountProvider::Claude)
            .await?;
        self.retarget_queue(&from.id, &recipe);
        let wait = rotation::wait_policy(&hit.scope);
        let interrupted = match wait {
            Wait::Now => self.interrupted_tasks().await,
            Wait::ForBackground => Vec::new(),
        };
        let mut note = Continuation {
            record: None,
            from: from.label.clone(),
            to: to.label.clone(),
            reason: hit.reason.clone(),
            until: hit.until.clone(),
        };
        let text = rotation::continuation_prompt(&note.from, &note.to, &note.reason, note.until.as_deref(), &interrupted);
        let (decision, notice) = build_switch_decision(
            &self.id,
            SwitchPlan {
                from,
                to,
                hit,
                trigger: RotationTrigger::Limit,
                ahead: None,
            },
            u32::try_from(interrupted.len()).unwrap_or(u32::MAX),
        );
        note.record = droppen_provider::rotation::record_decision_and_alert(&self.runs.host, Source::Claude, &decision, &notice);
        // Droppen-authored continuations never carry an explicit permission so
        // the session's latest stored pick governs the replacement process.
        let continuation_recipe = super::spawn::without_permission_mode(&recipe);
        let continuation = Pending {
            id: new_uuid(),
            text,
            images: Vec::new(),
            files: Vec::new(),
            fingerprint: continuation_recipe.fingerprint.clone(),
            recipe: Some(continuation_recipe.clone()),
            rotation_attempt: switches.saturating_add(1),
            continuation: Some(note),
        };
        match wait {
            Wait::Now => {
                // Steered messages went into a process that is about to go, so
                // they are undelivered again — and they were sent after the
                // message the continuation stands in for, so they go behind it.
                self.requeue_delivered();
                let wanted = match self.resolve_turn_permission(&continuation) {
                    Ok(resolved) => resolved.recipe.unwrap_or(continuation_recipe),
                    Err(reason) => {
                        self.fail_stale_permission(&continuation, &reason);
                        return Ok(());
                    }
                };
                // Known limitation: the old process still holds these in its stdin
                // until it exits, and claude may open a turn for one (refused by the
                // same limit) before it goes. The resumed process then receives the
                // same user message a second time. Not verified against the CLI's
                // behaviour at stdin EOF.
                if self.respawn_for(continuation, &wanted).await {
                    self.pump().await;
                }
            }
            Wait::ForBackground => {
                // The ordinary settings-change park does the waiting: the head
                // of the queue no longer fits the process, and the pump holds it
                // there while claude minds background work, up to the ceiling.
                //
                // Known limitation: messages already steered into the old
                // process' stdin run there, on the account that refused, while
                // this waits — nothing can take a line back out of a pipe.
                self.queue.push_front(continuation);
                self.publish();
                self.note_progress(None);
                self.pump().await;
            }
        }
        Ok(())
    }

    /// Nowhere to move the session: say so, and hold the queue.
    async fn hold_after_limit(&mut self, from: AccountRef, hit: &LimitHit, switches: u8, outcome: RotationOutcome) {
        let (decision, notice) = build_hold_decision(&self.id, &from, hit, outcome);
        droppen_provider::rotation::record_decision_and_alert(&self.runs.host, Source::Claude, &decision, &notice);
        self.set_hold(Some(Hold::from_limit(&from, hit, switches)));
        // Steered messages are in the old process' stdin and run whatever this
        // driver decides (the known limitation above); the pump opens their turns and then stops
        // at the hold.
        self.pump().await;
    }

    /// Ask a held queue's question again: has its limit lifted, or has an
    /// account appeared that the session can move to?
    ///
    /// Every watchdog tick, and whenever something that could change the answer
    /// happens elsewhere — an account's rest cleared, an account added or
    /// re-authorized, a quota reading with headroom
    /// ([`ClaudeCodeRuns::recheck_holds`]). An answer of "still nowhere"
    /// decides nothing: no row, no notification — the first decision already
    /// said so.
    pub(super) async fn recheck_hold(&mut self) {
        let Some(hold) = self.hold.clone() else { return };
        // From idle only. A turn in flight is claude answering something the
        // old process already had; moving now would cut it off.
        if self.turn.is_some() || self.replaying {
            return;
        }
        let Some(live) = self.live.clone() else { return };
        let family = ClaudeCodeLogin.model_family(live.resolved.as_deref().or(live.model.as_deref()));
        match evaluate_hold(
            &self.runs.host,
            AccountProvider::Claude,
            &self.id,
            live.account.as_deref(),
            &hold,
            family,
            rest::now_ms(),
        )
        .await
        {
            HoldCheck::StillHolding => {}
            HoldCheck::AccountChanged => {
                self.set_hold(None);
                self.pump().await;
            }
            HoldCheck::Lift => {
                self.lift_hold(hold).await;
            }
            HoldCheck::Switch(to, hit) => {
                let from = AccountRef {
                    id: hold.account.clone(),
                    label: hold.label.clone(),
                };
                self.set_hold(None);
                if let Err(error) = self.switch_account(&live, &from, &to, &hit, hold.switches).await {
                    tracing::warn!(session = %self.id, to = %to.id, %error, "cannot move a held session to the account that freed up");
                    self.set_hold(Some(hold));
                }
            }
        }
    }

    /// The held account's limit has lifted and nothing took the session over:
    /// continue the failed message there, then let the queue go.
    async fn lift_hold(&mut self, hold: Hold) {
        self.set_hold(None);
        if hold.continue_failed {
            if let Some(live) = self.live.clone() {
                // Clear explicit permission so `pump()` resolves the session's
                // latest stored pick when quota recovers.
                let fingerprint = Fingerprint {
                    resolved: None,
                    permission: None,
                    ..live
                };
                let recipe = match self
                    .recipe
                    .clone()
                    .filter(|recipe| recipe.fingerprint.account == fingerprint.account)
                {
                    Some(recipe) => Some(super::spawn::without_permission_mode(&recipe)),
                    None => {
                        let cwd = self.journalled_cwd();
                        match fingerprint.account.as_deref() {
                            Some(account) => self.runs.recipe_from_settings(&self.id, &fingerprint, cwd.as_deref(), account).await.ok(),
                            None => None,
                        }
                    }
                };
                self.queue.push_front(Pending {
                    id: new_uuid(),
                    text: rotation::resumed_prompt(&hold.label),
                    images: Vec::new(),
                    files: Vec::new(),
                    fingerprint,
                    recipe,
                    rotation_attempt: hold.switches,
                    continuation: None,
                });
            }
        }
        tracing::info!(session = %self.id, account = %hold.account, queued = self.queue.len(), "a held account's limit has lifted; continuing on it");
        self.publish();
        self.note_progress(self.turn.as_ref().map(|turn| turn.at));
        self.pump().await;
    }

    /// Let a held queue go because somebody acted.
    ///
    /// When the thing that released it is a message sent under another account
    /// — the user has moved the session by hand — the held messages follow it
    /// there rather than going back to the account that refused them. No
    /// continuation is queued: the person's own message is what comes next.
    pub(super) fn release_hold(&mut self, hold: Hold, newcomer: Option<&Pending>, why: &str) {
        let elsewhere = newcomer
            .and_then(|pending| pending.recipe.as_ref())
            .filter(|recipe| recipe.fingerprint.account.is_some() && recipe.fingerprint.account.as_deref() != Some(hold.account.as_str()));
        if let Some(recipe) = elsewhere {
            let recipe = recipe.clone();
            self.retarget_queue(&hold.account, &recipe);
        }
        tracing::info!(session = %self.id, account = %hold.account, queued = self.queue.len(), why, "released a queue held after a limit");
    }

    /// Change the hold, and the journal's copy of it.
    pub(super) fn set_hold(&mut self, hold: Option<Hold>) {
        self.hold = hold;
        self.runs.host.journal.mark_hold(&self.record, self.hold.clone());
    }

    /// Take the hold out, if there is one, clearing the journal's copy too.
    pub(super) fn take_hold(&mut self) -> Option<Hold> {
        let hold = self.hold.take();
        if hold.is_some() {
            self.runs.host.journal.mark_hold(&self.record, None);
        }
        hold
    }

    // ------------------------------------------------------ ahead of a limit

    /// Move this session off its account before a window of it runs out.
    ///
    /// Asked only at a quiet point — right after a turn ended normally, and
    /// before the pump starts the next one — and never while claude minds
    /// background work: the point of moving early is that nothing is cut off,
    /// so a subagent still running puts the question off to the next quiet
    /// point. The rules themselves are [`rotation::PoolView::plan_ahead`]'s.
    ///
    /// Only the binding and the queue move here. The process is replaced the
    /// next time the pump has something for it: the head of the queue then
    /// names the new account, and the ordinary settings-change path
    /// `--resume`s the conversation under it. No continuation prompt — nothing
    /// failed, so there is nothing to carry on from. `true` when it moved.
    pub(super) async fn rotate_ahead(&mut self) -> bool {
        let Some(threshold) = self.runs.rotate_ahead else { return false };
        if self.turn.is_some()
            || self.replaying
            || self.hold.is_some()
            || self.awaiting_background
            || !self.delivered_ahead.is_empty()
            || self.awaiting_user()
        {
            return false;
        }
        let Some(live) = self.live.clone() else { return false };
        let Some(from_id) = live.account.clone() else { return false };
        if self
            .runs
            .host
            .accounts
            .get(&from_id)
            .await
            .is_some_and(|a| a.kind == droppen_accounts::store::AccountKind::Local)
        {
            return false;
        }
        // Already on its way somewhere: a waiting message names another
        // account — a rotation's continuation, or somebody's own choice.
        if self.queue.iter().any(|pending| pending.fingerprint.account != live.account) {
            return false;
        }
        let family = ClaudeCodeLogin.model_family(live.resolved.as_deref().or(live.model.as_deref()));
        let background = self.minding_background().await;
        let scope = RotationScope {
            host: &self.runs.host,
            provider: AccountProvider::Claude,
            session_id: &self.id,
            from_id: &from_id,
            family,
        };
        let Some(AheadSwitch::Move(from, to, near)) = scope
            .plan_ahead_switch(threshold, background, &mut self.ahead_noted, rest::now_ms())
            .await
        else {
            return false;
        };
        match self.switch_ahead(&live, &from, &to, &near).await {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(
                    session = %self.id,
                    from = %from.id,
                    to = %to.id,
                    %error,
                    "cannot move this session ahead of its account's limit; staying"
                );
                false
            }
        }
    }

    /// Move this session from `from` to `to` ahead of `near` running out: a
    /// recipe for `to`, the binding, every queued message pointed at `to`, and
    /// the decision written down and announced.
    ///
    /// The recipe is built first, as [`Driver::switch_account`] builds it, so a
    /// failure leaves the session bound where it was.
    async fn switch_ahead(&mut self, live: &Fingerprint, from: &AccountRef, to: &AccountRef, near: &rotation::Near) -> Result<(), InjectError> {
        let recipe = match self.recipe.clone() {
            Some(base) => self.runs.retarget_recipe(&self.id, &base, &from.id, &to.id).await?,
            None => {
                let cwd = self.journalled_cwd();
                self.runs.recipe_from_settings(&self.id, live, cwd.as_deref(), &to.id).await?
            }
        };
        self.runs
            .host
            .accounts
            .bind_session_account(&self.id, Some(&to.id), AccountProvider::Claude)
            .await?;
        self.retarget_queue(&from.id, &recipe);
        let hit = LimitHit::new(near.class, &near.scope, near.resets_at_ms);
        let (decision, notice) = build_switch_decision(
            &self.id,
            SwitchPlan {
                from,
                to,
                hit: &hit,
                trigger: RotationTrigger::Ahead,
                ahead: Some(near),
            },
            0,
        );
        droppen_provider::rotation::record_decision_and_alert(&self.runs.host, Source::Claude, &decision, &notice);
        self.ahead_noted = None;
        self.publish();
        Ok(())
    }

    /// Where the journal says this process was started, for a recipe built
    /// from nothing.
    fn journalled_cwd(&self) -> Option<String> {
        self.runs
            .host
            .journal
            .read()
            .into_iter()
            .find(|record| record.run_id == self.record)
            .and_then(|record| record.cwd)
    }

    /// A recipe for a message read back out of the journal that names another
    /// account than the running process — a rotation's continuation and the
    /// messages it retargeted, parked when the server restarted — when that
    /// account is the one the session is bound to now.
    ///
    /// Built on the running process' recipe with the account swapped when this
    /// driver has one, and from the message's own settings when it does not
    /// (every re-attached driver, until a message brings one). Any other
    /// mismatch is not rebuilt, and the pump fails the message as before.
    pub(super) async fn recipe_for_binding(&self, next: &Pending) -> Option<Recipe> {
        let live = self.live.as_ref()?;
        let account = next.fingerprint.account.as_deref()?;
        if !next.fingerprint.fits_but_for_login(live) {
            return None;
        }
        let bound = self.runs.host.accounts.session_account_id_for(&self.id, AccountProvider::Claude).await?;
        if bound != account {
            return None;
        }
        let built = match (&self.recipe, live.account.as_deref()) {
            (Some(base), Some(from)) => self.runs.retarget_recipe(&self.id, base, from, account).await,
            _ => {
                let cwd = self.journalled_cwd();
                self.runs.recipe_from_settings(&self.id, &next.fingerprint, cwd.as_deref(), account).await
            }
        };
        match built {
            Ok(recipe) => {
                tracing::info!(session = %self.id, account, "rebuilt a journalled message's recipe for the account the session is bound to");
                Some(recipe)
            }
            Err(error) => {
                tracing::warn!(session = %self.id, account, %error, "cannot rebuild a journalled message for the session's account");
                None
            }
        }
    }

    /// Point every waiting message that was going to `from` at the account
    /// `template` bills instead.
    ///
    /// The environment is copied whole: it is the session's, not the
    /// message's — the Claude root, the account, the `rh-notify` token minted
    /// for this session — so every message for this session under one account
    /// has the same one. A message out of the journal has no recipe to rewrite,
    /// and only its fingerprint moves: it was accepted by the process that just
    /// failed, and the replacement is that process under another account.
    pub(super) fn retarget_queue(&mut self, from: &str, template: &Recipe) {
        let mut moved = 0usize;
        for pending in self.delivered_ahead.iter_mut().chain(self.queue.iter_mut()) {
            if pending.fingerprint.account.as_deref() != Some(from) {
                continue;
            }
            pending.fingerprint.account = template.fingerprint.account.clone();
            pending.fingerprint.credential = template.fingerprint.credential.clone();
            pending.fingerprint.compact_window = template.fingerprint.compact_window;
            if let Some(recipe) = pending.recipe.as_mut() {
                recipe.env = template.env.clone();
                recipe.fingerprint.account = template.fingerprint.account.clone();
                recipe.fingerprint.credential = template.fingerprint.credential.clone();
                recipe.fingerprint.compact_window = template.fingerprint.compact_window;
            }
            moved += 1;
        }
        if moved > 0 {
            tracing::debug!(session = %self.id, from, moved, "queued messages follow the session to its new account");
            self.note_progress(self.turn.as_ref().map(|turn| turn.at));
        }
    }

    /// The background tasks a respawn now would cut short, as the
    /// continuation lists them: what each was asked to do, and its output file
    /// when claude has written one.
    async fn interrupted_tasks(&self) -> Vec<rotation::Interrupted> {
        if self.background.is_empty() {
            return Vec::new();
        }
        let dir = self.task_output_dir().await;
        let mut tasks = Vec::with_capacity(self.background.len());
        for task in &self.background.entries {
            let output = match &dir {
                Some(dir) => {
                    let path = dir.join(format!("{}.output", task.id));
                    tokio::fs::metadata(&path).await.is_ok().then(|| path.display().to_string())
                }
                None => None,
            };
            tasks.push(rotation::Interrupted {
                description: task
                    .description
                    .0
                    .clone()
                    .filter(|description| !description.trim().is_empty())
                    .unwrap_or_else(|| format!("后台任务 {}", task.id)),
                output,
            });
        }
        tasks
    }

    /// A continuation about to restart the process, after waiting for
    /// background work: if the wait ran out with tasks still going, say which
    /// in its text and in the log.
    pub(super) async fn account_for_interruptions(&mut self, mut next: Pending) -> Pending {
        if self.background.is_empty() {
            return next;
        }
        let Some(note) = next.continuation.clone() else { return next };
        let interrupted = self.interrupted_tasks().await;
        next.text = rotation::continuation_prompt(&note.from, &note.to, &note.reason, note.until.as_deref(), &interrupted);
        if let Some(record) = note.record {
            let count = u32::try_from(interrupted.len()).unwrap_or(u32::MAX);
            if let Err(error) = self.runs.host.accounts.rotation_log().set_interrupted(record, count) {
                tracing::warn!(session = %self.id, %error, "cannot record what an account switch interrupted");
            }
            self.runs.host.announce(Source::Claude, &self.id);
        }
        next
    }

    /// The main thread wrote a line with no turn in flight: claude opened one.
    ///
    /// # The turn nobody asked for
    ///
    /// A turn normally starts because this server wrote a prompt into stdin,
    /// which is why [`Driver::start_turn`] was for a long time the only place
    /// one could begin. claude 2.1.231 has a second way in, and it is not rare:
    /// a background task that finishes while the session is between turns wakes
    /// the main agent with its `task_notification`, and the CLI then runs a
    /// whole turn on its own — `system:init`, assistant messages, tool results,
    /// `result` — with nothing on stdin to have started it.
    ///
    /// Read off a real session (`3c002577`, 2026-08-30): three `result` lines
    /// went out where this server had opened two turns, and the turn it had not
    /// opened ran for two and a half minutes. Two user-visible failures came out
    /// of that gap, and both are this function:
    ///
    /// * the session read **idle** while its main thread was working, because
    ///   the phase only ever moved when a prompt was written;
    /// * a message sent during such a turn was judged to be arriving *between*
    ///   turns, so [`Driver::pump`] wrote it straight into stdin — where the CLI
    ///   folded it into the turn already running, answered it inside somebody
    ///   else's reply, and left no `user` entry in the transcript at all. "My
    ///   message disappeared", exactly.
    ///
    /// The rule fixes both at once, and the second one without a line of new
    /// queue code: an implicit turn is a turn, so `pump` holds the next message
    /// and the machinery that already exists journals it and delivers it when
    /// the `result` lands.
    ///
    /// # What may not open one
    ///
    /// Everything hangs off the discriminator in [`classify_value`], and the
    /// exclusions are the load-bearing part:
    ///
    /// * a **forwarded child event** — a background subagent's stream,
    ///   republished on the parent's stdout — is that subagent working, not this
    ///   thread. It is the ordinary state of an idle session that dispatched
    ///   background work, and a turn opened on one would never end;
    /// * a **`system` line**, `task_progress` and `task_updated` included, for
    ///   the same reason;
    /// * **`init`**, pointedly. Every process writes one at start-up, so a turn
    ///   opened on an init would be opened by a session that has done nothing —
    ///   and the notification-driven turn's own init arrives *before* its first
    ///   assistant line anyway, so nothing is lost by waiting for the latter;
    /// * a **`result`**, stale or duplicated: results only ever close, and a
    ///   result with no turn is handled where it always was, in
    ///   [`Driver::on_result`].
    ///
    /// A replay never reaches here at all — [`Driver::replay`] reconstructs
    /// rather than opens — so a re-attach mid-implicit-turn is decided by the
    /// same evidence and the same `replay_open` policy as any other turn.
    pub(super) fn on_speech(&mut self) {
        if self.turn.is_some() {
            return;
        }
        // The idle shutdown has already closed this process' stdin and is
        // waiting for it to go. Whatever it writes on the way out belongs to the
        // ending rather than to a turn, and opening one here would have
        // [`Driver::finish`] report a shutdown this server asked for as a failed
        // injection, with a notification to match.
        if self.retiring {
            return;
        }
        tracing::info!(session = %self.id, "claude opened a turn of its own; following it");
        // Marked in the recording, because the forensic question a flight log is
        // read for — why does this session say it is working — has a different
        // answer here than two lines above: there is no `stdin` line before this
        // `turn-open`, and there never will be.
        let turn = Turn {
            // The helper the replay's reconstruction uses, and for the same
            // reason: a run this session has already published is the one the
            // composer is looking at, and opening a second would leave the first
            // running for ever.
            run: self.launching_turn(),
            at: self.link.at(),
            seq: self.seq,
            ladder: None,
            // Real by observation. `provisional` is for a turn opened on a
            // *guess* — a steered message the CLI may have folded into somebody
            // else's turn — and the settle that judges it would close this one
            // in the middle of a long tool call. What is in flight here is not
            // in doubt: claude is talking.
            provisional: false,
            rotation_attempt: 0,
            asked_at_ms: None,
        };
        // Deliberately no journal mark. `start_turn` writes one because the
        // prompt it wrote is the only evidence its turn exists; this turn's
        // evidence is claude's own stdout, which a re-attach replays from byte
        // zero and reads as a turn in flight without any help — see
        // [`Driver::replay`]. The one case where a mark earns its keep here is a
        // message queued behind this turn, and `Cmd::Deliver` records the
        // offset when that happens.
        self.set_phase(Phase::Working);
        self.turn = Some(turn);
    }
}
