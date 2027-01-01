//! The queue pump, background-task waits, and settings-change respawns for [`Driver`].

use super::super::*;

/// Effective settings resolved for a queued [`Pending`] message against the
/// session's stored permission pick.
pub(in super::super) struct ResolvedTurn {
    pub(in super::super) fingerprint: Fingerprint,
    pub(in super::super) recipe: Option<Recipe>,
    /// True when a stored safe pick must tighten a live process whose mode is
    /// unknown (`running_permission().is_none()`), overriding `accepted_by(None)`.
    pub(in super::super) tighten_unknown: bool,
}

/// The most recent write anywhere in a directory: its own mtime, and its
/// entries', whichever is newest. `None` when the directory is not there.
///
/// The entries are the whole point, and reading the directory alone was a bug.
/// A directory's mtime moves when an entry is created, renamed or removed — and
/// never when one is *written to*. Claude creates a background agent's
/// transcript when the agent starts and then streams into it for as long as the
/// agent runs, so a directory whose last agent was dispatched a minute ago looks
/// untouched while every agent in it is still working. Measured on a live
/// session with two running background agents: the directory 133 seconds stale,
/// the transcripts inside it written that same second — a probe reading only the
/// directory calls that session quiet, and drops the tasks that prove it is not.
///
/// One shallow pass, no recursion: both directories this is asked about hold
/// files, not trees.
pub(in super::super) async fn newest_write(dir: &Path) -> Option<SystemTime> {
    let mut newest = tokio::fs::metadata(dir).await.ok()?.modified().ok();
    let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
        return newest;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let Ok(at) = entry.metadata().await.and_then(|meta| meta.modified()) else {
            continue;
        };
        if newest.is_none_or(|seen| at > seen) {
            newest = Some(at);
        }
    }
    newest
}

/// Whether [`Driver::pump_step`] should immediately process the next queued
/// message (e.g. after refusing/failing a message or finishing a respawn) or
/// stop until an external event arrives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PumpStep {
    Continue,
    Stop,
}

impl Driver {
    // --------------------------------------------------------------- queue

    /// Start the next message, if the process is free and fits it.
    ///
    /// Loops over synchronous rejections, unrebuildable failures, and respawns
    /// without recursion so a long queue of refused messages never overflows
    /// the stack.
    pub(in super::super) async fn pump(&mut self) {
        while self.pump_step().await == PumpStep::Continue {}
    }

    async fn pump_step(&mut self) -> PumpStep {
        // Deliberately not gated on `ready`: stdin is buffered, so a message
        // written before `init` is simply the first thing claude reads — and
        // waiting for `init` to write it deadlocks a fresh session outright,
        // because claude 2.1.231 given `--session-id` under stream-json does
        // not say `init` until it has read a first message. (Its hooks run and
        // report; the init line just never comes.) remote-hand mints the id,
        // so delivery must not wait for a line that is itself waiting for
        // delivery.
        // A question open is a turn in flight, whatever `turn` says: claude is
        // blocked mid-turn, and the respawn a queued settings change could
        // bring would end it — and take the question with it.
        if self.turn.is_some() || self.replaying || self.awaiting_user() {
            return PumpStep::Stop;
        }
        // Steered messages first, and not as a policy choice: they are already
        // in claude's stdin, so the CLI will answer them before anything
        // written afterwards whatever this driver believes. Reading them in a
        // different order would only make the bookkeeping disagree with the
        // process.
        //
        // Read for folds once more first: a message claude took into the turn
        // that just ended has no turn of its own coming, and the poll may not
        // have come round since it landed. See `absorb`.
        if !self.delivered_ahead.is_empty() {
            self.absorb().await;
        }
        if let Some(delivered) = self.delivered_ahead.pop_front() {
            self.set_awaiting(false);
            // Published before the phase moves, exactly as the ordinary path
            // below does it: a reader that caught the two in the other order
            // would see a session `working` on a message it was still counting
            // as queued, and report the queue as one longer than it is.
            self.publish();
            self.start_delivered_turn(&delivered);
            return PumpStep::Stop;
        }
        // A limit with nowhere to go: the account that refused gets nothing
        // more until its limit lifts or somebody acts. Checked after the
        // steered messages, because those are in claude's stdin already and
        // run whatever this driver decides.
        if self.hold.is_some() {
            self.set_awaiting(false);
            self.set_phase(Phase::Idle);
            return PumpStep::Stop;
        }
        // A permission switch is outstanding: nothing goes in until it is
        // settled, because a message written now would run in whichever mode
        // wins. Settling it pumps again.
        if self.switch.is_pending() {
            return PumpStep::Stop;
        }
        let Some(mut next) = self.queue.pop_front() else {
            self.set_awaiting(false);
            self.on_idle_pump().await;
            return PumpStep::Stop;
        };
        // The other quiet point: an idle session about to start a turn. A
        // reading another session made since may have taken this account to the
        // edge; a move now retargets this message too, and sends it down the
        // respawn path below instead of into the account that is running out.
        let Some(mut resolved) = self.resolve_or_fail_stale(&next) else {
            return PumpStep::Continue;
        };
        if self.runs.rotate_ahead.is_some() && !resolved.tighten_unknown && resolved.fingerprint.accepted_by(self.live.as_ref()) {
            self.queue.push_front(next);
            self.rotate_ahead().await;
            let Some(again) = self.queue.pop_front() else {
                return PumpStep::Stop;
            };
            next = again;
            let Some(again_resolved) = self.resolve_or_fail_stale(&next) else {
                return PumpStep::Continue;
            };
            resolved = again_resolved;
        }
        if !self.takes_resolved(&resolved) {
            // The permission mode alone, where the process can be switched to
            // it in place: no restart, so no wait behind background work
            // either. The message goes in once the switch is confirmed.
            if self.switch_for(&resolved.fingerprint).await {
                self.queue.push_front(next);
                self.set_awaiting(false);
                self.publish();
                return PumpStep::Stop;
            }
            // A journalled message for the account the session is bound to now
            // gets a recipe for it; see [`Driver::recipe_for_binding`].
            if next.recipe.is_none() {
                if let Some(recipe) = self.recipe_for_binding(&next).await {
                    // Keep what the message itself asked for, not the old
                    // process's mode copied into the rebuilt recipe.
                    let permission = next.fingerprint.permission.take();
                    next.fingerprint = Fingerprint {
                        permission,
                        ..recipe.fingerprint.clone()
                    };
                    next.recipe = Some(recipe);
                    let Some(again_resolved) = self.resolve_or_fail_stale(&next) else {
                        return PumpStep::Continue;
                    };
                    resolved = again_resolved;
                }
            }
            let Some(wanted) = resolved.recipe else {
                self.fail_unrebuildable_message(&next, &resolved.fingerprint);
                return PumpStep::Continue;
            };
            // A changed auto-compact window alone is not worth that trade, nor
            // the wait below: the message goes to the process that is running,
            // which keeps the old window until its background work is done.
            if self.window_waits_for_background(&resolved.fingerprint).await {
                tracing::info!(
                    session = %self.id,
                    tasks = self.background.len(),
                    "the account's auto-compact window changed; the process keeps the old one until its background work is done"
                );
                self.take_settings(&next);
                self.set_awaiting(false);
                self.publish();
                self.start_turn(next).await;
                return PumpStep::Stop;
            }
            // A settings change is a *restart*, and a restart kills whatever the
            // process was minding in the background — the exact thing residents
            // exist to stop happening. So the message waits at the head of the
            // queue instead, and the session says why: the alternative is
            // silently trading somebody's half-hour background job for a model
            // switch they could have made a minute later.
            if self.minding_background().await && !self.waited_long_enough() {
                tracing::info!(
                    session = %self.id,
                    tasks = self.background.len(),
                    "a settings change is waiting for claude's background work to finish"
                );
                self.queue.push_front(next);
                self.set_awaiting(true);
                self.set_phase(Phase::Idle);
                self.publish();
                return PumpStep::Stop;
            }
            // A rotation's continuation that waited for background work, and
            // is going now with some of it still running, says what it cut.
            let next = self.account_for_interruptions(next).await;
            // The replacement says nothing until it reads something — the same
            // CLI behaviour the gate above documents — so the head of the queue
            // goes straight in rather than waiting on its `init`.
            return if self.respawn_for(next, &wanted).await {
                PumpStep::Continue
            } else {
                PumpStep::Stop
            };
        }
        let Some(next) = self.maybe_respawn_for_mcp(next).await else {
            return PumpStep::Stop;
        };
        self.take_settings(&next);
        self.set_awaiting(false);
        self.publish();
        self.start_turn(next).await;
        PumpStep::Stop
    }

    /// Resolve `pending`'s effective fingerprint and spawn recipe against the
    /// session's currently stored permission pick without mutating `pending`.
    pub(in super::super) fn resolve_turn_permission(&self, pending: &Pending) -> Result<ResolvedTurn, String> {
        let live_mode = self.running_permission();
        let policy = if pending.fingerprint.chat {
            droppen_provider::LivePermissionPolicy::Ignore
        } else {
            droppen_provider::LivePermissionPolicy::TightenDangerous
        };
        let explicit = (!pending.inherited_permission)
            .then_some(pending.fingerprint.permission.as_deref())
            .flatten();
        if let droppen_provider::LivePermission::Stored(mode) =
            self.runs.host.live_permission(Source::Claude, &self.id, explicit, live_mode.as_deref(), policy)
        {
            if !crate::models::is_known_live_claude_permission(&mode) {
                self.runs.host.reject_or_clear_stale_live_permission(Source::Claude, &self.id, "Claude Code", &mode, live_mode.as_deref())?;
                let mut fingerprint = pending.fingerprint.clone();
                if pending.inherited_permission {
                    fingerprint.permission = None;
                }
                return Ok(ResolvedTurn {
                    fingerprint,
                    recipe: pending.recipe.clone(),
                    tighten_unknown: false,
                });
            }
            let mut fingerprint = pending.fingerprint.clone();
            fingerprint.permission = Some(mode.clone());
            let recipe = pending.recipe.as_ref().map(|recipe| super::spawn::with_permission_mode(recipe, &mode));
            return Ok(ResolvedTurn {
                fingerprint,
                recipe,
                tighten_unknown: live_mode.is_none(),
            });
        }
        let mut fingerprint = pending.fingerprint.clone();
        if pending.inherited_permission {
            fingerprint.permission = None;
        }
        Ok(ResolvedTurn {
            fingerprint,
            recipe: pending.recipe.clone(),
            tighten_unknown: false,
        })
    }

    /// Whether the live process can run `resolved` without switching or respawning.
    pub(in super::super) fn takes_resolved(&self, resolved: &ResolvedTurn) -> bool {
        !resolved.tighten_unknown && self.takes(&resolved.fingerprint)
    }

    /// Resolve `next` against stored picks; on stale-pick refusal, fail `next`
    /// and return `None` so [`Self::pump`] continues to the next queued item.
    fn resolve_or_fail_stale(&mut self, next: &Pending) -> Option<ResolvedTurn> {
        match self.resolve_turn_permission(next) {
            Ok(resolved) => Some(resolved),
            Err(reason) => {
                self.fail_stale_permission(next, &reason);
                None
            }
        }
    }

    /// Fail a dequeued message whose stored permission pick was rejected on a dangerous live process.
    pub(in super::super) fn fail_stale_permission(&mut self, next: &Pending, reason: &str) {
        self.receipt(next, ReceiptStatus::Failed);
        self.fail_message(reason);
        self.set_awaiting(false);
        self.publish();
    }

    /// Fail a journalled message that needs a process replacement but carries no spawn recipe.
    fn fail_unrebuildable_message(&mut self, next: &Pending, effective_fp: &Fingerprint) {
        let differs = self.differences_from_live(effective_fp);
        tracing::error!(session = %self.id, %differs, "a re-delivered message no longer fits the process running this session");
        self.receipt(next, ReceiptStatus::Failed);
        self.fail_message(&format!(
            "this message needs {differs}, which means a new process, and the settings to start one \
             did not survive the server restart — send it again"
        ));
        self.publish();
    }

    /// Take what the message going in says about the process it is going into.
    ///
    /// Two things a driver can be missing, both taken **once** and only from a
    /// message that fits the running process — which is to say from a message
    /// describing a process equivalent to it — or from one that differs only in
    /// an auto-compact window the process keeps while it minds background work
    /// ([`Driver::window_waits_for_background`]). Such a recipe carries the
    /// account's new window, so a respawn started from it is the process the
    /// account now asks for, and the fingerprint it records says so:
    ///
    /// * the **recipe**, which is what a re-attached driver has no other way to
    ///   get: the journal remembers the settings but cannot hold an environment
    ///   (it carries the account's token), so until a message brings one the
    ///   recovery ladder has nothing to spawn. Equivalent only in what it
    ///   *names*: a message that fits by naming no model, effort or permission
    ///   mode — every cross-session message does — brings a command line without
    ///   them, and [`Driver::relink`] fills them back in from `live` before
    ///   anything is spawned from it;
    /// * the **fingerprint**, when the record this driver adopted predates the
    ///   field. Unknown accepted this message rather than judging it, and the
    ///   message is now the best evidence there is about what the process will
    ///   answer to — so it becomes the answer, and every message after it is
    ///   compared properly again.
    ///
    /// Both from the same message, deliberately: taken apart they could describe
    /// two different processes, and the pair is what a respawn re-creates.
    ///
    /// The heal is written to disk immediately. An unknown that stayed in the
    /// record would come back unknown on the next restart, and the next server
    /// would have to guess all over again — which is the whole failure this is
    /// here to end.
    fn take_settings(&mut self, pending: &Pending) {
        // A message read back out of the journal has neither, so there is
        // nothing to take: it is delivered on the strength of the vetting the
        // *previous* server did, and says nothing this one did not already know.
        let Some(recipe) = pending.recipe.as_ref() else { return };
        if self.recipe.is_none() {
            self.recipe = Some(recipe.clone());
        }
        if self.live.is_some() {
            return;
        }
        tracing::info!(
            session = %self.id,
            "adopted a resident whose settings were never recorded; taking them from the message going into it"
        );
        // `Settle` because this is the attach still working out what it
        // inherited, a message later than the replay: the record named no
        // settings, and this is the line that says which ones it now has.
        self.live = Some(pending.fingerprint.clone());
        self.note_fingerprint();
    }

    /// Whether claude is still looking after work a turn left running.
    ///
    /// Two signals, and the first is the real one. `system:background_tasks_changed`
    /// carries claude's whole live task list every time it changes (2.1.231), so
    /// the set is authoritative whenever it has been seen.
    ///
    /// The second is a mtime on the subagent transcripts, and it is here for the
    /// case the first cannot cover: the shim's replay ring can overflow while no
    /// server is attached, and a `task_started` lost in that gap would leave the
    /// set saying "nothing running" about an agent that very much is. Reading a
    /// directory per settings change is cheap, and the window is short enough
    /// that the false positives it also produces — a turn that ran a *foreground*
    /// subagent looks the same — cost seconds rather than minutes.
    pub(in super::super) async fn minding_background(&self) -> bool {
        !self.background.is_empty() || self.subagents_recently_active().await
    }

    /// Whether a message wanting `wanted` goes to the running process although
    /// its auto-compact window is not the one that process started with: the
    /// window is the only difference, and the process is minding background
    /// work. Neither restarted under that work nor parked behind it, the
    /// message runs where the session is; the new window arrives with the
    /// first message after the work is done, or with the next replacement the
    /// process gets for a reason of its own. See
    /// [`Fingerprint::fits_but_for_compact_window`]. Never to a process whose
    /// permission mode a failed switch put in doubt ([`Driver::vouched_for`]).
    pub(super) async fn window_waits_for_background(&self, wanted: &Fingerprint) -> bool {
        self.live.as_ref().is_some_and(|live| wanted.fits_but_for_compact_window(live))
            && self.vouched_for(wanted)
            && self.minding_background().await
    }

    /// Whether anything claude's background work writes to was written to just now.
    ///
    /// The corroborating half of [`Driver::minding_background`], and the only
    /// evidence available about work whose events did not survive. Deliberately
    /// short-windowed, because it also fires for a *foreground* subagent and
    /// every second of the window is a second a settings change waits for
    /// nothing.
    ///
    /// Two places, because background work comes in two shapes and neither one
    /// covers the other. A background **Agent** streams a transcript into the
    /// session's `subagents/` directory; a background **Bash** writes no
    /// transcript at all, only its `<task-id>.output` under
    /// [`ClaudeCodeRuns::task_root`]. A replayed set of the second kind has
    /// no witness in the first place, so both are read and the newest wins.
    async fn subagents_recently_active(&self) -> bool {
        let Some(file) = crate::sessions::claude::find_claude_session_file_including_archived(&self.runs.host.paths, &self.id).await else {
            return false;
        };
        let mut newest = newest_write(&crate::sessions::transcript::subagent_dir(&file)).await;
        if let Some(tasks) = self.task_output_dir().await {
            // `Option<SystemTime>` orders `None` below every `Some`, so this is
            // "the newer of the two, or whichever one exists".
            newest = newest.max(newest_write(&tasks).await);
        }
        newest
            .and_then(|at| SystemTime::now().duration_since(at).ok())
            .is_some_and(|quiet| quiet < SUBAGENT_QUIET)
    }

    /// Where this session's background tasks write their output, if it exists yet.
    ///
    /// Found rather than built: the directory sits under a slug of the working
    /// directory, and that slug mangles separators and non-ASCII in ways not
    /// worth reproducing from this side. The session id below it is unique, so
    /// one shallow scan of the root finds it without knowing the encoding.
    ///
    /// Not cached, because the answer changes from `None` to a path the first
    /// time the session runs a background task, and a cache primed before that
    /// would be wrong for the life of the process. The scan is a `read_dir` of a
    /// directory with one entry per project and a `stat` each, and it only runs
    /// on the rare paths — a replay boundary, a parked settings change, an idle
    /// sweep — never per line.
    pub(in super::super) async fn task_output_dir(&self) -> Option<PathBuf> {
        let mut entries = tokio::fs::read_dir(&self.runs.task_root).await.ok()?;
        while let Ok(Some(entry)) = entries.next_entry().await {
            let candidate = entry.path().join(&self.id).join("tasks");
            if tokio::fs::metadata(&candidate).await.is_ok() {
                return Some(candidate);
            }
        }
        None
    }

    /// Throw away background tasks the replay invented.
    ///
    /// A replayed `task_started` whose `task_finished` fell off the end of the
    /// shim's ring — or was written while no server was attached, or belonged
    /// to a process that died mid-task — comes back as a task that will never
    /// finish. Nothing ever removes it: `task_finished` is the only thing that
    /// does, and it already went past. The set is then permanently non-empty,
    /// [`Driver::minding_background`] is permanently true, and the first
    /// message that asks for a different model is parked behind it for the life
    /// of the process. Since a parked session sits at `Phase::Idle`, Stop
    /// refuses it too: there is no way out at all.
    ///
    /// So a replayed set is *provisional* until something outside the replay
    /// agrees with it. The witness is a fresh file: claude streams a background
    /// agent's transcript and a background command's output while they run, so
    /// real background work at the moment of an attach has written something in
    /// the last few seconds — see [`Driver::subagents_recently_active`] for the
    /// two places it writes. Nothing on disk means nothing is running, and the
    /// set is dropped.
    ///
    /// Only ever runs at the replay boundary. A `task_started` seen live is
    /// claude telling this driver, in this process' lifetime, that a task
    /// began; there is nothing provisional about that one.
    pub(in super::super) async fn settle_background(&mut self) {
        if self.background.is_empty() {
            return;
        }
        if self.subagents_recently_active().await {
            tracing::info!(
                session = %self.id,
                tasks = self.background.len(),
                "the replay's background tasks are corroborated by fresh subagent/task output; keeping them"
            );
            return;
        }
        let ghosts = self.background.len();
        self.background.clear();
        tracing::warn!(
            session = %self.id,
            ghosts,
            "the replay left background tasks with no sign of life on disk; dropping them rather than holding the queue for ever"
        );
        self.publish();
    }

    /// Put `next` back at the head of the queue and replace the process with
    /// one it fits.
    ///
    /// The one place a settings change is carried out, shared by the two ways
    /// of asking for it: [`Driver::pump`] reaching a head the running process
    /// cannot answer, and [`Driver::restart_for_steer`] being told to stop
    /// waiting. Both have to leave the same state behind — the message first in
    /// the queue, no park outstanding, and the mirror saying so before a
    /// restart nobody is watching takes seconds — and two copies of that is how
    /// they would stop agreeing.
    ///
    /// Returns whether there is a process to pump the queue into: a respawn
    /// that failed set `fatal` and closed the link, and the driver's own loop
    /// is what winds the session up, with nothing written at it.
    pub(in super::super) async fn respawn_for(&mut self, next: Pending, wanted: &Recipe) -> bool {
        self.queue.push_front(next);
        // Whatever this session was waiting for, it is not waiting any more.
        self.set_awaiting(false);
        self.publish();
        self.respawn(wanted).await;
        self.fatal.is_none()
    }

    /// Replace the running process with one started under `recipe`.
    ///
    /// Only ever from idle, so the polite shutdown is most of it: stdin
    /// closes and claude exits zero. A CLI that will not — one minding
    /// background work — is stopped the way a retirement stops it, `SIGTERM`
    /// and then `SIGKILL` ([`Driver::escalate_stop`]), so that it can end the
    /// background tasks it started in sessions of their own before anything
    /// harder is tried. A replacement that cannot be started leaves the closed
    /// link in place on purpose — the driver's own `recv` sees the end
    /// immediately and winds the session up through the one path that does
    /// that properly.
    pub(in super::super) async fn respawn(&mut self, recipe: &Recipe) {
        tracing::info!(session = %self.id, "the session's settings changed; restarting claude");
        let tasks = self.background.len();
        let (stage, exited) = self.stop_for_replacement().await;
        // What happened to the background tasks is what the way it ended
        // allows: `SIGTERM` or an exit of its own let claude end them, and a
        // `SIGKILL` reaches its process group only.
        if !exited {
            tracing::error!(session = %self.id, tasks, "claude did not exit even after SIGKILL; starting its replacement anyway");
        } else if stage == RetireStage::Killed && tasks > 0 {
            tracing::warn!(
                session = %self.id,
                tasks,
                "claude had to be killed; background tasks it ran in sessions of their own may still be running"
            );
        } else {
            tracing::info!(session = %self.id, tasks, ?stage, "the replaced claude exited");
        }
        // Always a resume from here: the process being replaced has written the
        // transcript this one has to continue, whatever selector started it.
        match self.relink(recipe, Selector::Resume).await {
            Ok(()) => {}
            Err(error) => {
                tracing::error!(session = %self.id, %error, "cannot restart claude under the new settings");
                self.fatal = Some(error.to_string());
            }
        }
    }

    /// Stop the process [`Driver::respawn`] replaces, climbing the stop ladder
    /// a retirement for settings does ([`Driver::begin_stopping`]), and wait
    /// for it to exit. The last rung reached, and whether the exit was seen.
    async fn stop_for_replacement(&mut self) -> (RetireStage, bool) {
        let mut stage = self.begin_stopping().await;
        loop {
            let deadline = tokio::time::Instant::now() + self.stop_grace(stage);
            loop {
                match tokio::time::timeout_at(deadline, self.link.recv()).await {
                    Ok(Some(_)) => continue,
                    Ok(None) => return (stage, true),
                    Err(_) => break,
                }
            }
            match self.escalate_stop(stage, true) {
                Some(next) => stage = next,
                None => return (stage, false),
            }
        }
    }

    /// Put a freshly spawned process behind this driver, retiring the old one.
    ///
    /// Shared by the settings respawn and by the recovery ladder, which is what
    /// keeps the two from drifting: both have to retire the outgoing journal
    /// record, drop the outgoing sidecars, and go back to `Starting` with
    /// nothing writable until the replacement says `init`.
    ///
    /// Also the one place a setting the recipe leaves open is filled in from
    /// the process being replaced, for every caller at once: a message that
    /// named no permission mode asked for the session as it runs, not for the
    /// CLI's default. See [`super::spawn::with_open_settings_from`].
    pub(in super::super) async fn relink(&mut self, recipe: &Recipe, selector: Selector) -> Result<(), InjectError> {
        let settled = match &self.live {
            Some(live) => super::spawn::with_open_settings_from(recipe, live),
            None => recipe.clone(),
        };
        let recipe = &settled;
        // Nothing is steered into a process this driver is replacing: whatever
        // was written to the outgoing one's stdin is going nowhere, and the
        // record about to be written names the *new* process. Keeping that
        // invariant here rather than at each caller is what lets the journal's
        // `steered` flag mean one thing — "the process this record names has
        // this line in its stdin" — which is the whole basis on which an attach
        // declines to send it again.
        self.requeue_delivered();
        // Nothing replaces a process with a question open — see `pump` — so
        // this is the recovery ladder's, already done; and if not, the process
        // that asked is about to be gone either way.
        self.close_questions(QuestionState::Expired, "the process that asked it is being replaced");
        // Whatever the outgoing process was thinking, it is not thinking it
        // any more.
        self.draft.end();
        // The backlog moves to the new record with the process it is waiting
        // for, so a crash between the two spawns leaves the messages attached to
        // whichever record survives rather than to neither.
        let queued = self.backlog(Pending::recorded);
        let spawned = self
            .runs
            .spawn_link(&self.lease.respawn_permit(), &self.id, recipe, selector, Some(&self.record), &queued)
            .await?;
        self.swap_mcp_on_relink(spawned.mcp_lease);
        self.sidecars = spawned.sidecars;
        self.link = spawned.link;
        self.record = spawned.record;
        // A queue held because one account refused is not held against a
        // process on another; one restarted on the same account (the recovery
        // ladder) still is, and the new record has to say so.
        if self
            .hold
            .as_ref()
            .is_some_and(|hold| recipe.fingerprint.account.as_deref() != Some(hold.account.as_str()))
        {
            self.hold = None;
        }
        if self.hold.is_some() {
            self.runs.host.journal.mark_hold(&self.record, self.hold.clone());
        }
        // Known again, whatever it was before: this driver started the process
        // itself, and the record it just wrote says the same thing. What mode
        // it runs in is its own word again, once its `init` says.
        self.live = Some(recipe.fingerprint.clone());
        self.cli_permission = None;
        self.switch = PermissionSwitch::default();
        if recipe.workdir.is_some() {
            self.cwd = recipe.workdir.clone();
        }
        self.started_at_wall = Some(SystemTime::now());
        self.idle_guard.reset_for_respawn();
        self.recipe = Some(recipe.clone());
        self.ready = false;
        // A replacement is a fresh process with nothing behind it: its shim has
        // written no bytes, so there is no history and nothing to suppress.
        self.replaying = false;
        self.replay_open = false;
        self.replay_marked = false;
        self.replay_gapped = false;
        self.pending_turn = None;
        self.idle_since = None;
        // Session-only cron jobs and scheduled wakeups live only in the old
        // process's memory and die with it.
        self.scheduled.clear();
        // The background tasks belonged to the process that is gone, and
        // claude does not hand them to its successor: whatever became of them
        // (see `respawn`), they are no longer this session's. A fresh process
        // only announces the list when it *changes*, so a set carried across
        // would never be contradicted and would hold every later settings
        // change hostage to work this session no longer has.
        if !self.background.is_empty() {
            tracing::info!(
                session = %self.id,
                tasks = self.background.len(),
                "the replaced process's background tasks are no longer this session's"
            );
            self.background.clear();
        }
        // The mirror first, the phase second: the phase pokes the feed, and
        // the frame that poke produces should already have the cleared tasks
        // and the moved backlog in it.
        self.publish();
        self.set_phase(Phase::Starting);
        self.publish();
        Ok(())
    }
}
