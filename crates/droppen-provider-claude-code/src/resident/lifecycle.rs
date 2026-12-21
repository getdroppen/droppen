//! Message delivery, resident spawns, and the requests the routes hand a running driver, for [`ClaudeCodeRuns`].

use super::*;

impl ClaudeCodeRuns {
    /// The channel claude session `id`'s draft is published on.
    ///
    /// Its driver's [`droppen_provider::drafts::DraftWriter`] is the only thing that writes to it
    /// in a running server; a test of the feed stands in for that driver here.
    pub fn draft_channel(&self, id: &str) -> Arc<tokio::sync::watch::Sender<droppen_provider::drafts::Draft>> {
        self.host.drafts.channel(&self.host.key_of(Source::Claude, id))
    }

    /// The writer a driver for session `id` publishes its draft through.
    pub(super) fn draft_writer(&self, id: &str) -> droppen_provider::drafts::DraftWriter {
        droppen_provider::drafts::DraftWriter::new(self.draft_channel(id))
    }

    /// Claude's part of the session list's snapshot ([`ProviderRuns::add_to`]): every resident.
    pub(crate) fn claude_driver_states(&self, states: &mut DriverStatesBuilder) {
        for (id, handle) in self.residents.lock().expect("residents poisoned").iter() {
            states.resident(self.host.key_of(Source::Claude, id), handle.info());
        }
    }

    /// Hand a message to this session's resident, starting one if needed.
    ///
    /// The spawn happens here, and only the first one: a `claude` that is
    /// missing, unexecutable or refused by the shim is a failure of *this*
    /// request and is reported as one. Everything afterwards is the driver's.
    ///
    /// `msg.qid` is the queue id to deliver under, when the send path chose
    /// one; `None` mints one. `msg.placement` is where it waits in a running
    /// resident's queue; the message that starts one is its first.
    ///
    /// # Returns only once the message is on disk
    ///
    /// The caller answers `200` the moment this returns, and a server killed
    /// the instant after has nothing to hand the next one but the journal. A
    /// message that starts a resident is in the record it is born with (see
    /// [`ClaudeCodeRuns::start_resident`]). One posted to a resident that is
    /// already running is the driver's to write down, so this waits until it
    /// has — the same wait the queue routes and the codex send already make.
    /// Posting and returning, as this once did, answered `200` while the message
    /// was still sitting in the driver's inbox, and a `SIGKILL` in that window
    /// lost a message the user had been told was accepted.
    pub(super) async fn deliver(self: &Arc<Self>, gate: &SpawnGate, id: &str, msg: Outbound<'_>, recipe: Recipe) -> Result<Delivery, InjectError> {
        self.deliver_with_cold(gate, id, msg, recipe.clone(), recipe).await
    }

    /// [`Self::deliver`], carrying a separate `cold_recipe` used whenever no
    /// live resident accepts the message under `gate` (including the retry pass
    /// after an exiting driver drops `recorded` unanswered).
    pub(super) async fn deliver_with_cold(
        self: &Arc<Self>,
        gate: &SpawnGate,
        id: &str,
        msg: Outbound<'_>,
        live_recipe: Recipe,
        cold_recipe: Recipe,
    ) -> Result<Delivery, InjectError> {
        let Outbound {
            text,
            images,
            files,
            qid,
            placement,
        } = msg;
        let qid = qid.unwrap_or_else(new_uuid);
        let mut cold_recipe = Some(cold_recipe);
        // Up to three passes: if an exiting driver ended before recording this
        // message (even if a sibling concurrent send already spawned its
        // replacement), the next pass delivers cleanly to the replacement or
        // starts a fresh cold resident.
        for _ in 0..3 {
            // Serialized across sessions rather than per session, because what
            // is being protected is the gap between "no resident in the map"
            // and "one in the map": a second send arriving inside it would start
            // a second claude against the same transcript. Spawns are rare and
            // take milliseconds, so a per-key lock map would cost more than it
            // saves.
            let mut permit = gate.permit().await;
            let Some((queued, recorded)) = self.post_to_existing(id, &qid, text, &images, &files, &live_recipe, placement) else {
                let spawn_recipe = cold_recipe.take().expect("start_resident runs at most once");
                self.clone()
                    .start_resident(id, Box::new(Pending::with_id(qid, text, images, files, spawn_recipe)), &mut permit)
                    .await?;
                return Ok(Delivery {
                    queued: false,
                    position: None,
                    interrupted: false,
                });
            };
            // The message is in a driver's inbox, so the gap the gate guards is
            // closed. Waiting for the journal under it would hold every other
            // session's sends behind one driver that is busy recovering.
            drop(permit);
            #[cfg(test)]
            self.host.step("posted to the resident", Source::Claude, Some(id));
            match wait_recorded(id, queued, recorded).await {
                Ok(LandOutcome::Landed(landed)) => {
                    return Ok(Delivery {
                        queued,
                        position: queued.then_some(landed.position),
                        interrupted: landed.interrupted,
                    });
                }
                Ok(LandOutcome::Rejected(reason)) => {
                    return Err(InjectError::message(reason));
                }
                Err(_) => {
                    // Dropped unanswered: the driver ended before it reached this
                    // message, which is therefore neither queued nor written down
                    // anywhere. Silently losing it is what used to happen here.
                    tracing::warn!(session = %id, "a resident ended before it recorded a message sent to it; sending it again");
                }
            }
        }
        Err(InjectError::message("claude ended before this message could be recorded; send it again"))
    }

    /// Post to the resident already running, if there is one that will take it,
    /// and say whether the message waits behind a turn and when it is on disk.
    ///
    /// `None` means "start one": either there was no entry, or the driver
    /// behind it has stopped reading — which is the moment between the process
    /// exiting and the driver clearing its own entry.
    fn post_to_existing(
        &self,
        id: &str,
        qid: &str,
        text: &str,
        images: &[String],
        files: &[String],
        recipe: &Recipe,
        placement: Placement,
    ) -> Option<(bool, tokio::sync::oneshot::Receiver<LandOutcome>)> {
        let mut residents = self.residents.lock().expect("residents poisoned");
        let handle = residents.get(id)?;
        let pending = Box::new(Pending::with_id(qid.to_string(), text, images.to_vec(), files.to_vec(), recipe.clone()));
        let (recorded, on_disk) = tokio::sync::oneshot::channel();
        if handle
            .tx
            .send(Cmd::Deliver {
                pending,
                placement,
                recorded,
            })
            .is_err()
        {
            // The driver is gone and its entry is debris. Clearing it here
            // rather than waiting for the driver's own cleanup is what saves
            // the caller from having to retry.
            residents.remove(id);
            return None;
        }
        #[cfg(any(test, feature = "test-support"))]
        self.note_deliver_enqueued();
        Some((handle.state().phase != Phase::Idle, on_disk))
    }

    /// Start a resident for this session and give it the first message.
    async fn start_resident(self: Arc<Self>, id: &str, first: Box<Pending>, permit: &mut SpawnPermit<'_>) -> Result<(), InjectError> {
        // Never cold-start a fresh resident onto an archived session (for
        // example if an archive completed while a send was racing retirement):
        // `find_claude_session_file` hides archived transcripts, which would
        // otherwise select `Selector::Fresh` (`--session-id`) and leak a live
        // process on an archived session.
        if crate::sessions::claude::archive::is_claude_archived(&self.host.paths, id) {
            return Err(InjectError::message("Claude session is archived; unarchive it before sending a message"));
        }

        // The whole-machine claim, held for as long as the process lives rather
        // than for one turn: a resident *is* the session's occupancy, and a
        // second instance starting its own against the same transcript is the
        // interleaving this lock exists to stop.
        permit.claim(Source::Claude, id).map_err(|error| match error {
            ClaimError::Busy { holder } => InjectError::message(busy_message(holder)),
            ClaimError::Io(error) => InjectError::Internal(format!("cannot claim this session: {error}")),
        })?;

        // A session that already has a transcript is resumed; one that does not
        // is being created, and `--session-id` is what makes the id the client
        // was already told about the one claude writes under.
        let selector = match crate::sessions::claude::find_claude_session_file(&self.host.paths, id).await {
            Some(_) => Selector::Resume,
            None => Selector::Fresh,
        };
        // A message this server was handed always brings a recipe; the only
        // messages that do not are the ones read back out of the journal, and
        // those are never the reason a process is being started.
        let Some(recipe) = first.recipe.clone() else {
            return Err(InjectError::Internal("a message with no recipe cannot start a resident".to_string()));
        };
        // The record is born holding this message, so the window in which a send
        // has been accepted and nothing on disk knows about it is the spawn
        // itself rather than the whole of the CLI's start-up.
        let spawned = self.spawn_link(permit, id, &recipe, selector, None, &[first.recorded(false)]).await?;

        let shared = Arc::new(Mutex::new(ResidentState {
            phase: Phase::Starting,
            stalled: false,
            queued: 1,
            queued_messages: vec![first.preview(false)],
            background: 0,
            tasks: Vec::new(),
            awaiting_background: false,
            turn_started_at: Some(iso8601(SystemTime::now())),
            question: None,
            permission: None,
            model: recipe.fingerprint.running_name().map(str::to_owned),
            turbo: None,
            permission_mode: recipe.fingerprint.running_permission(None),
            requested_permission_mode: recipe.fingerprint.requested_permission(),
            scheduled: Some(0),
        }));
        let (tx, rx) = mpsc::unbounded_channel();
        self.residents.lock().expect("residents poisoned").insert(
            id.to_string(),
            Handle {
                tx: tx.clone(),
                shared: shared.clone(),
            },
        );
        #[cfg(test)]
        self.host.step("resident mapped", Source::Claude, Some(id));
        // The turn is visible from the moment the caller is told it was
        // accepted, and not from the moment claude gets around to saying it is
        // listening. Nothing may be written to a process before `system:init`,
        // so the driver cannot open the real turn yet — and a session that reads
        // as idle for the second or two a cold CLI takes to boot is a message
        // that, as far as the phone can tell, vanished. Replaced by the driver's
        // own entry as soon as there is one, and by the failure if the process
        // dies before there is.
        self.host.publish_run(Source::Claude, id, running_turn(id));

        let driver = Driver {
            runs: self.clone(),
            id: id.to_string(),
            cwd: recipe.workdir.clone(),
            started_at_wall: Some(SystemTime::now()),
            sidecars: spawned.sidecars,
            link: spawned.link,
            record: spawned.record,
            live: Some(recipe.fingerprint.clone()),
            cli_permission: None,
            switch: PermissionSwitch::default(),
            recipe: Some(recipe),
            tx,
            rx,
            shared,
            lease: permit.lease(),
            queue: VecDeque::from([*first]),
            delivered_ahead: VecDeque::new(),
            absorb: AbsorbWatch::default(),
            turn: None,
            ready: false,
            heard: Instant::now(),
            replaying: false,
            replay_open: false,
            replay_marked: false,
            pending_turn: None,
            idle_since: None,
            seq: 0,
            fatal: None,
            background: BackgroundTasks::default(),
            scheduled: ScheduledTasks::default(),
            awaiting_background: false,
            awaiting_since: None,
            deaths: VecDeque::new(),
            rung: 0,
            recovering: false,
            retiring: false,
            retire_reason: None,
            retire_stage: RetireStage::None,
            retire_deadline: None,
            retire_permit: None,
            boot_retire_waiter: None,
            idle_guard: droppen_provider::idle_exit::IdleChildGuard::new(false),
            retire_cleanup: droppen_provider::ArchiveCleanup::default(),
            retire_child_targets: Vec::new(),
            retire_claude_pid: 0,
            parked_deliveries: Vec::new(),
            retire_waiters: Vec::new(),
            archived_at_attach: false,
            limit_hint: limits::HintSlot::default(),
            ahead_noted: None,
            hold: None,
            asked: Vec::new(),
            pending_permissions: Vec::new(),
            replay_asked: Vec::new(),
            replay_permissions: Vec::new(),
            replay_declines: Vec::new(),
            replay_gapped: false,
            draft: self.draft_writer(id),
            phase_moved: std::sync::atomic::AtomicBool::new(false),
            pending_slash_model: None,
            mcp_lease: spawned.mcp_lease,
            mcp_refresh: false,
        };
        driver.backfill_live_picks();
        tokio::spawn(driver.run());
        Ok(())
    }

    /// Best-effort cleanup of the per-resident `0600` `--mcp-config` file once
    /// its Claude process has exited, been replaced, failed to launch, or been
    /// archived. Keyed by shim id so a dying resident can never delete a
    /// racing replacement's config file.
    pub(crate) fn remove_mcp_config(&self, shim_id: Option<&str>) {
        if let Some(shim_id) = shim_id {
            let _ = std::fs::remove_file(self.mcp_configs_dir.join(format!("claude-{shim_id}.json")));
        }
    }

    /// Start one shim-held claude and record it, without touching the map.
    ///
    /// Shared by the first spawn and by the driver's respawn, which is what
    /// keeps the journal record and the sidecar naming identical between them.
    pub(super) async fn spawn_link(
        &self,
        permit: &SpawnPermit<'_>,
        id: &str,
        recipe: &Recipe,
        selector: Selector,
        retiring: Option<&str>,
        queued: &[Queued],
    ) -> Result<Spawned, InjectError> {
        // On a fresh install no attachment has created this directory yet.
        // Do not claim the capability in the journal if preparing it failed.
        if recipe.fingerprint.uploads {
            tokio::fs::create_dir_all(self.host.paths.uploads_dir())
                .await
                .map_err(|error| InjectError::message(format!("cannot prepare the uploads directory: {error}")))?;
        }
        // Fresh sidecars for every spawn, never reused. The outgoing shim
        // unlinks its socket path on its way out and only checks that the path
        // still names *a* socket, so a replacement that bound the same path
        // would have it unlinked from under it.
        let sidecars = Sidecars::new(self.host.shim_dir.clone(), new_uuid());
        let mut args: Vec<String> = STREAM_FLAGS.iter().map(|flag| (*flag).to_string()).collect();
        match selector {
            Selector::Fresh => args.extend(["--session-id".to_string(), id.to_string()]),
            Selector::Resume => args.extend(["--resume".to_string(), id.to_string()]),
            // The second rung of the recovery ladder. claude answers under a new
            // id, which arrives in `system:init` and is followed by
            // [`Driver::adopt`] like any other fork — the one place in this file
            // that has always had to cope with the CLI renaming a session.
            Selector::Fork => args.extend(["--resume".to_string(), id.to_string(), "--fork-session".to_string()]),
        }
        args.extend(recipe.args.iter().cloned());
        let mcp_setup = self.prepare_claude_mcp(id, sidecars.id(), recipe.fingerprint.chat).await;
        if let Some(path) = &mcp_setup.config_path {
            spawn::insert_mcp_config_arg(&mut args, path);
        }

        // Built here rather than kept on the recipe: it is a reading of the
        // model and account the recipe already names, and a rotation's swapped
        // environment must be read, not a stale copy of the old one.
        let mut env = recipe.env.clone();
        spawn::enforce_auto_compaction(&mut env, recipe.fingerprint.running_name());

        #[cfg(test)]
        droppen_provider::testing::shims_run_as(crate::shims::SHIMS);
        let link = match shim::spawn_via_shim(Spawn {
            permit,
            sidecars: &sidecars,
            program: "claude",
            args: &args,
            workdir: recipe.workdir.as_deref(),
            env: &env,
            buffer_bytes: None,
        })
        .await
        {
            Ok(link) => link,
            Err(error) => {
                self.remove_mcp_config(Some(sidecars.id()));
                return Err(InjectError::Message(format!("failed to launch claude: {error}")));
            }
        };
        #[cfg(test)]
        self.host.step("claude started", Source::Claude, Some(id));

        let record = new_uuid();
        // The outgoing record goes only once the incoming process exists, so a
        // crash in between leaves something to clean up rather than nothing.
        if let Some(retiring) = retiring {
            self.host.journal.remove(retiring);
        }
        self.host.journal.add(runs::RunRecord {
            run_id: record.clone(),
            source: Source::Claude,
            session_id: id.to_string(),
            cwd: recipe.workdir.as_ref().map(|dir| dir.to_string_lossy().into_owned()),
            cli_pid: link.claude_pid(),
            started_at: iso8601(std::time::SystemTime::now()),
            pid_token: procs::start_token(link.claude_pid()),
            resident: true,
            shim: Some(sidecars.id().to_string()),
            payload: ClaudeRun {
                fingerprint: Some(recipe.fingerprint.clone()),
                // A process that has not been written to yet has no turn in
                // flight, whatever the one it replaces was in the middle of.
                turn_at: None,
                // What it does inherit is the backlog: the messages that made
                // this spawn happen, and that this process exists to answer.
                queued: queued.to_vec(),
                hold: None,
            },
        });
        tracing::info!(session = %id, pid = link.claude_pid(), shim = %sidecars.id(), ?selector, "started a resident claude");
        Ok(Spawned {
            link,
            sidecars,
            record,
            mcp_lease: mcp_setup.lease,
        })
    }

    /// Ask every resident holding its queue after a limit to look again —
    /// something that could free an account for it has just happened. A
    /// resident holding nothing ignores it.
    pub(crate) fn recheck_holds(&self) {
        let residents = self.residents.lock().expect("residents poisoned");
        for handle in residents.values() {
            let _ = handle.tx.send(Cmd::Recheck);
        }
    }

    /// [`ClaudeCodeRuns::recheck_holds`] for a quota reading with headroom,
    /// which arrives once per turn per session: at most once every
    /// [`READING_RECHECK_EVERY`], because the watchdog's tick is the net under
    /// it anyway.
    pub(super) fn recheck_holds_after_reading(&self) {
        let mut last = self.reading_recheck.lock().expect("reading recheck poisoned");
        if last.is_some_and(|at| at.elapsed() < READING_RECHECK_EVERY) {
            return;
        }
        *last = Some(Instant::now());
        drop(last);
        self.recheck_holds();
    }

    /// Take a message back out of a session's queue before it goes in.
    ///
    /// Asked of the driver rather than done to the queue directly, for the
    /// reason every other decision in this file is the driver's: the queue is
    /// its state, and a route that reached into it would be racing the pump
    /// that is about to write its head to claude.
    pub(crate) async fn drop_queued(&self, id: &str, qid: &str) -> QueueOutcome {
        self.ask(id, |reply| Cmd::Drop { qid: qid.to_string(), reply }).await
    }

    /// Hand a queued message to claude now, ahead of the turn in flight.
    pub(crate) async fn steer_queued(&self, id: &str, qid: &str) -> QueueOutcome {
        self.ask(id, |reply| Cmd::Steer { qid: qid.to_string(), reply }).await
    }

    /// Put a question to a session's driver and wait for its answer.
    ///
    /// The sender is cloned out from under the map lock before anything is
    /// awaited: holding the residents lock across an await would block every
    /// send in the server behind one driver's inbox.
    async fn ask(&self, id: &str, build: impl FnOnce(tokio::sync::oneshot::Sender<QueueOutcome>) -> Cmd) -> QueueOutcome {
        let tx = {
            let residents = self.residents.lock().expect("residents poisoned");
            match residents.get(id) {
                Some(handle) => handle.tx.clone(),
                None => return QueueOutcome::NoResident,
            }
        };
        let (reply, answer) = tokio::sync::oneshot::channel();
        if tx.send(build(reply)).is_err() {
            // The driver has stopped reading, which is the moment between the
            // process exiting and its entry being cleared. Nothing is queued
            // there any more, whatever the map still says.
            return QueueOutcome::NoResident;
        }
        answer.await.unwrap_or(QueueOutcome::NoResident)
    }

    /// Stop what a resident is doing. `false` when there is nothing to stop.
    ///
    /// Only posts the request: the ladder that follows is timed by the driver,
    /// because only the driver knows whether the turn ended in between.
    ///
    /// `Starting` counts, and that is not a technicality. The window between a
    /// send being accepted and `system:init` arriving is exactly the window a
    /// cold CLI, a bad `--resume` id or a wedged launch sits in — the times a
    /// user is *most* likely to press Stop — and refusing it there left the only
    /// escape being to wait out a process that was never going to answer.
    pub(crate) fn interrupt_resident(&self, id: &str) -> bool {
        let residents = self.residents.lock().expect("residents poisoned");
        let Some(handle) = residents.get(id) else { return false };
        if handle.state().phase == Phase::Idle {
            return false;
        }
        handle.tx.send(Cmd::Interrupt).is_ok()
    }

    /// Ask a resident to stop one background task.
    ///
    /// Checked against the list this server publishes rather than sent blind.
    /// claude answers `stop_task` with success for a task it cannot find, so a
    /// blind pass-through would report "stopped" for a typo, a stale row, or a
    /// task that finished while the request was in flight — three different
    /// things that all need to read as *not what you asked for*. The mirror is
    /// the same list the client's button was drawn from, so agreeing with it is
    /// the check that matches what the user was looking at.
    ///
    /// A task the mirror does not name is [`StopTaskOutcome::NoSuchTask`] even
    /// when claude might still know it — the honest report of a race, not a
    /// claim that the task never existed.
    pub(crate) fn stop_resident_task(&self, id: &str, task_id: &str) -> StopTaskOutcome {
        let residents = self.residents.lock().expect("residents poisoned");
        let Some(handle) = residents.get(id) else {
            return StopTaskOutcome::NoResident;
        };
        if !handle.state().tasks.iter().any(|task| task.id == task_id) {
            return StopTaskOutcome::NoSuchTask;
        }
        if handle
            .tx
            .send(Cmd::StopTask {
                task_id: task_id.to_string(),
            })
            .is_err()
        {
            // The driver has stopped reading, which is the moment between the
            // process exiting and its entry being cleared. Its tasks went with
            // it, whatever the mirror still says.
            return StopTaskOutcome::NoResident;
        }
        StopTaskOutcome::Asked
    }

    /// The question a claude session's resident is blocked on, by request id:
    /// the oldest, when it is somehow holding more than one.
    ///
    /// Read off the mirror, so it answers what was true a moment ago. Every
    /// caller goes on to [`ClaudeCodeRuns::answer_question`], which asks the
    /// driver and is told the truth.
    pub(crate) fn open_question(&self, id: &str) -> Option<String> {
        self.residents.lock().expect("residents poisoned").get(id)?.state().question
    }

    /// Answer a question claude is blocked on, or dismiss it.
    ///
    /// The driver does the whole of it — the compare-and-set on the record and
    /// the write to claude's stdin — because it is the one task that knows
    /// whether the question is still open: a question withdrawn, or a turn
    /// stopped, in the moment the request was in flight is answered
    /// [`AnswerOutcome::Unknown`] rather than written into a turn that has
    /// moved on.
    pub(crate) async fn answer_question(&self, id: &str, request_id: &str, reply: Reply, by: Option<String>) -> AnswerOutcome {
        let tx = {
            let residents = self.residents.lock().expect("residents poisoned");
            match residents.get(id) {
                Some(handle) => handle.tx.clone(),
                None => return AnswerOutcome::NoResident,
            }
        };
        let (respond, answer) = tokio::sync::oneshot::channel();
        let command = Cmd::Answer {
            request_id: request_id.to_string(),
            reply,
            by,
            respond,
        };
        if tx.send(command).is_err() {
            return AnswerOutcome::NoResident;
        }
        answer.await.unwrap_or(AnswerOutcome::NoResident)
    }

    /// Hand the user's decision on a tool permission prompt to the live
    /// resident for `id`.
    pub(crate) async fn respond_permission(&self, id: &str, request_id: &str, reply: PermissionReply, by: Option<String>) -> PermissionOutcome {
        let tx = {
            let residents = self.residents.lock().expect("residents poisoned");
            match residents.get(id) {
                Some(handle) => handle.tx.clone(),
                None => return PermissionOutcome::NoResident,
            }
        };
        let (respond, answer) = tokio::sync::oneshot::channel();
        let command = Cmd::RespondPermission {
            request_id: request_id.to_string(),
            reply,
            by,
            respond,
        };
        if tx.send(command).is_err() {
            return PermissionOutcome::NoResident;
        }
        answer.await.unwrap_or(PermissionOutcome::NoResident)
    }
}

/// The outbound message handed to [`ClaudeCodeRuns::deliver`] and
/// [`ClaudeCodeRuns::deliver_with_cold`].
pub(super) struct Outbound<'a> {
    /// Prompt text to send to the resident.
    pub(super) text: &'a str,
    /// Image attachment paths carried beside the prompt.
    pub(super) images: Vec<String>,
    /// File attachment paths carried beside the prompt.
    pub(super) files: Vec<String>,
    /// Queue id chosen by the send path; `None` mints a fresh one.
    pub(super) qid: Option<String>,
    /// Where the message waits in a running resident's queue.
    pub(super) placement: Placement,
}

#[cfg(test)]
impl<'a> Outbound<'a> {
    /// A plain-text message with no attachments, no preset queue id, and
    /// default queue placement.
    pub(super) fn text(text: &'a str) -> Self {
        Self {
            text,
            images: Vec::new(),
            files: Vec::new(),
            qid: None,
            placement: Placement::default(),
        }
    }
}

/// Which session a spawn asks claude for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Selector {
    /// `--session-id`: a session that has no transcript yet, named in advance so
    /// the id the client was told is the one claude writes under.
    Fresh,
    /// `--resume`: carry on the transcript that is already there.
    Resume,
    /// `--resume --fork-session`: carry the history into a *new* id, for a
    /// resume that keeps failing before it can say it is listening.
    Fork,
}

/// One freshly started process and the two records that name it.
pub(super) struct Spawned {
    pub(super) link: Link,
    pub(super) sidecars: Sidecars,
    /// The `runs.json` entry, so the driver can retire its own.
    pub(super) record: String,
    /// Process-scoped extra MCP proxy lease, dropped when replaced or exited.
    pub(super) mcp_lease: Option<Arc<dyn droppen_provider::McpLease>>,
}
