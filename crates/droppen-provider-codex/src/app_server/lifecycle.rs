//! A session's app server from reservation to exit: delivery, start, adoption, and death.

use super::*;

impl CodexRuns {
    /// The state of a codex session's run: its app server's, whenever there is
    /// a handle (even one that has nothing to say yet), and otherwise the runs
    /// map's, where a `codex exec` run adopted from the previous server is.
    pub(crate) fn codex_injection(&self, id: &str) -> Option<Injection> {
        if let Some(handle) = self.codex_handle(id) {
            return handle.injection();
        }
        self.host.run_injection(Source::Codex, id)
    }

    /// Codex's part of the session list's snapshot ([`ProviderRuns::add_to`]): the app servers
    /// the list is to show, and the state of every app server's run.
    pub(crate) fn codex_driver_states(&self, states: &mut DriverStatesBuilder) {
        for (id, handle) in self
            .codex_servers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(_, h)| h.visible())
        {
            states.resident(self.host.key_of(Source::Codex, id), handle.info());
        }
        for (id, handle) in self.codex_servers.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            if let Some(injection) = handle.injection() {
                states.run(self.host.key_of(Source::Codex, id), injection);
            }
        }
    }

    /// A dead CLI must not take already-accepted, undelivered messages with it.
    pub(crate) fn codex_dead(&self, mut record: runs::RunRecord<CodexRun>) {
        let mut state = record.payload.codex.clone().unwrap_or_default();
        let interrupted = state.interrupt_requested || state.injection.as_ref().is_some_and(|i| i.interrupted);
        let unfinished = state.active.take().is_some() || state.queue.iter().any(|q| q.request.is_some());
        state.active_message = None;
        for message in &mut state.queue {
            if message.request.take().is_some() {
                message.uncertain = true;
            }
        }
        state.interrupt_requested = false;
        state.paused = true;
        state.pending_permissions.clear();
        state.active_mcp_calls.clear();
        if unfinished {
            state.injection = Some(Injection {
                state: InjectionRunState::Failed,
                error: droppen_http::openapi_ext::Nullable(Some(
                    "Codex App Server exited. Queued messages are retained; inspect the transcript before resending any unacknowledged delivery."
                        .into(),
                )),
                interrupted,
                started_at: record.started_at.clone(),
                finished_at: droppen_http::openapi_ext::Nullable(Some(iso8601(SystemTime::now()))),
            });
        }
        record.payload.codex = Some(state.clone());
        let id = record.session_id.clone();
        let account = record.payload.codex_account.clone();
        self.cancel_stored_permissions(&id);
        self.host.withdraw_run(Source::Codex, &id);
        self.remove_mcp_config(record.shim.as_deref());
        if state.archived {
            self.host.journal.remove(&record.run_id);
        } else {
            self.host.journal.add(record);
        }
        let (tx, rx) = mpsc::unbounded_channel();
        drop(rx);
        self.codex_servers.lock().unwrap_or_else(|e| e.into_inner()).insert(
            id,
            Handle {
                tx,
                shared: Arc::new(Mutex::new(state)),
                account,
                starting: Default::default(),
                retire_signal: Arc::new(RetireSignal::new()),
            },
        );
    }

    pub(crate) async fn codex_queue_action(&self, id: &str, qid: &str, steer: bool) -> QueueOutcome {
        let Some(handle) = self.codex_handle(id) else {
            return QueueOutcome::NoResident;
        };
        // Refused at once rather than waited for: its driver takes nothing off
        // the queue until the app server has answered.
        if handle.starting() {
            return QueueOutcome::Refused {
                reason: "Codex is still starting this session; try again once it has answered".into(),
            };
        }
        if handle.alive() {
            return handle.queue_action(qid, steer).await;
        }
        if steer {
            return QueueOutcome::Unreachable;
        }
        let Some(mut record) = self.app_server_record(id) else {
            return QueueOutcome::NoResident;
        };
        {
            let mut state = handle.shared.lock().unwrap_or_else(|e| e.into_inner());
            let Some(index) = state.queue.iter().position(|m| m.id == qid) else {
                return QueueOutcome::Unknown;
            };
            state.queue.remove(index);
            record.payload.codex = Some(state.clone());
        }
        // Persist to SQLite outside the in-memory `handle.shared` lock.
        self.host.journal.add(record);
        self.host
            .note_receipt(Source::Codex, id, qid, droppen_sessions::delivery::ReceiptStatus::Failed);
        QueueOutcome::Done
    }

    /// The row of session `id`'s app server, as Codex reads it.
    fn app_server_record(&self, id: &str) -> Option<runs::RunRecord<CodexRun>> {
        app_server_record(&self.host.journal, id)
    }

    pub(crate) fn codex_handle(&self, id: &str) -> Option<Handle> {
        self.codex_servers.lock().unwrap_or_else(|e| e.into_inner()).get(id).cloned()
    }

    pub(crate) async fn codex_deliver(
        self: &Arc<Self>,
        gate: &SpawnGate,
        id: Option<&str>,
        cwd: Option<&str>,
        text: &str,
        options: &SendOptions,
        account: Option<CodexAccount>,
    ) -> Result<(String, Sent), InjectError> {
        // A new thread: nobody can name it before its app server does, so no
        // other start can be for it, and the gate it takes its permit from is
        // given up at once rather than held while it starts. Its id is claimed
        // once codex has picked it.
        let Some(id) = id else {
            let message = prepare_message(&self.host.paths, text, options).await?;
            let mut permit = gate.permit().await;
            permit.ungate();
            let (id, handle) = self.codex_spawn(&mut permit, None, cwd, options, account, None).await?;
            let sent = handle.deliver(message, Placement::default())?.taken().await?;
            return Ok((id, sent));
        };
        let live_message = prepare_message(&self.host.paths, text, options).await?;
        let mut cold_options = options.starting();
        let mut skipped_notices: Vec<String> = Vec::new();
        let mut stale = droppen_provider::StalePicks::default();
        // A stale stored permission pick must never block a send that left
        // permission open; explicit caller choices are already validated above.
        if options.permission.is_none() {
            if let Some(permission) = cold_options.permission.as_deref() {
                if let Err(reason) = codex_permission_flags(permission) {
                    tracing::warn!(
                        session = %id,
                        permission,
                        %reason,
                        "skipping stored Codex permission on cold resume because it is no longer supported"
                    );
                    skipped_notices.push(format!(
                        "Skipped saved permission mode \"{}\" on resume because Codex no longer supports it.",
                        self.host.redact(permission)
                    ));
                    stale.permission = cold_options.permission.take();
                }
            }
        }
        // Likewise, drop a stale stored effort when Codex's own model cache
        // explicitly lists this model and does not accept that rung. Stored
        // model ids are kept even if absent from `models_cache.json` so custom
        // endpoints/gateways work identically to Claude.
        if options.effort.is_none() {
            if let Some(effort) = cold_options.effort.as_deref() {
                let (models, list_source) =
                    crate::models::codex_models(&crate::sessions::codex::CodexHome::of(&self.host.paths).models_cache()).await;
                if list_source == droppen_provider::models::ModelListSource::Cache {
                    let known_efforts = cold_options
                        .model
                        .as_deref()
                        .and_then(|wanted| models.iter().find(|entry| entry.id == wanted))
                        .and_then(|entry| entry.efforts.as_ref());
                    if let Some(efforts) = known_efforts {
                        if !efforts.iter().any(|allowed| allowed == effort) {
                            tracing::warn!(
                                session = %id,
                                effort,
                                model = ?cold_options.model,
                                "skipping stored Codex effort on cold resume because it is unsupported for the active model"
                            );
                            skipped_notices.push(format!(
                                "Skipped saved effort \"{}\" on resume because Codex does not support it for the active model.",
                                self.host.redact(effort)
                            ));
                            stale.effort = cold_options.effort.take();
                        }
                    }
                }
            }
        }
        let cold_message =
            if cold_options.model == options.model && cold_options.effort == options.effort && cold_options.permission == options.permission {
                live_message.clone()
            } else {
                prepare_message(&self.host.paths, text, &cold_options).await?
            };
        // The gate is held to decide where the message goes and to reserve the
        // session for it, and not while an app server starts, an old one shuts
        // down or the driver takes the message: those take minutes at worst,
        // and every other send would wait them out.
        for attempt in 0..5 {
            let mut permit = gate.permit().await;
            if let Some(handle) = self.codex_handle(id) {
                if handle.is_retiring() {
                    drop(permit);
                    if handle.wait_retired().await == RetirePhase::TimedOut {
                        return Err(InjectError::message(
                            "Codex App Server did not exit after SIGTERM; terminate the stuck process and retry",
                        ));
                    }
                    continue;
                }
                let state = handle.shared.lock().unwrap_or_else(|e| e.into_inner());
                if state.archived || state.archive_request.is_some() {
                    return Err(InjectError::message(
                        "Codex session is archived or awaiting archive confirmation; refresh the session list",
                    ));
                }
            }
            let wanted = account.as_ref().map(|account| account.id.as_str());
            let existing = self.codex_handle(id).filter(Handle::alive);
            // Into the session's own app server, running or still starting: its
            // channel keeps the order, so the gate goes before the wait.
            if let Some(handle) = existing.as_ref().filter(|handle| handle.runs_as(wanted)) {
                match handle.deliver(live_message.clone(), options.placement()) {
                    Ok(delivery) => {
                        permit.ungate();
                        match delivery.taken_raw().await {
                            Ok(result) => return Ok((id.to_owned(), result?)),
                            Err(_) if attempt < 4 && (handle.is_retiring() || !self.codex_handle(id).is_some_and(|cur| cur.same_as(handle))) => {
                                // Driver retired cleanly while idle before
                                // taking this message (or a sibling send already
                                // replaced it); wait for lease release and retry.
                                if handle.is_retiring() && handle.wait_retired().await == RetirePhase::TimedOut {
                                    return Err(InjectError::message(
                                        "Codex App Server did not exit after SIGTERM; terminate the stuck process and retry",
                                    ));
                                }
                                continue;
                            }
                            Err(_) => return Err(InjectError::message("Codex App Server disconnected")),
                        }
                    }
                    Err(_) if attempt < 4 && (handle.is_retiring() || !self.codex_handle(id).is_some_and(|cur| cur.same_as(handle))) => {
                        drop(permit);
                        if handle.is_retiring() && handle.wait_retired().await == RetirePhase::TimedOut {
                            return Err(InjectError::message(
                                "Codex App Server did not exit after SIGTERM; terminate the stuck process and retry",
                            ));
                        }
                        continue;
                    }
                    Err(error) => return Err(error),
                }
            }
            // A live app-server holds the credential it was started with, so a
            // message for another account cannot go into it. From idle the process
            // is retired and resumed under the new one; mid-turn it is the same
            // refusal a second message would get, because killing a turn the user is
            // watching is not what changing an account means.
            if existing.as_ref().is_some_and(Handle::busy) {
                return Err(InjectError::message("a message is already running for this session"));
            }
            // Also excludes a legacy codex exec inherited during this upgrade.
            if self
                .codex_injection(id)
                .is_some_and(|injection| injection.state == InjectionRunState::Running)
            {
                return Err(InjectError::message("a message is already running for this session"));
            }
            // Reserved, with the message on its way: a send for this session from
            // here on queues behind it instead of starting a second app server.
            let (starting, delivery) = self.codex_starting(id, wanted.map(str::to_owned), cold_message)?;
            permit.ungate();
            if let Some(existing) = existing {
                retire(&existing).await?;
            }
            self.codex_spawn(&mut permit, Some(id), cwd, &cold_options, account, Some(starting))
                .await?;
            for notice in &skipped_notices {
                self.host.record_notice(Source::Codex, id, notice.clone());
            }
            if !stale.is_empty() {
                if let Some(picks) = self.host.picks.get() {
                    picks.clear_stale_picks(Source::Codex, id, &stale);
                }
            }
            let sent = delivery.taken().await?;
            return Ok((id.to_owned(), sent));
        }
        Err(InjectError::message("Codex App Server disconnected"))
    }

    /// Reserve session `id` for an app server about to start under `account`
    /// for `message`: its handle in the map, marked starting for that message,
    /// in place of whatever was there (what a dead process left stays on view
    /// meanwhile), with the message on its way ([`Handle::starting_for`]).
    /// The session's feed and the list are told at once, not left to their
    /// next poll. Under the spawn gate.
    pub(super) fn codex_starting(self: &Arc<Self>, id: &str, account: Option<String>, message: Message) -> Result<(Starting, Delivery), InjectError> {
        let mut servers = self.codex_servers.lock().unwrap_or_else(|e| e.into_inner());
        let state = servers
            .get(id)
            .map(|before| before.shared.lock().unwrap_or_else(|e| e.into_inner()).clone())
            .unwrap_or_default();
        let (handle, rx, delivery) = Handle::starting_for(state, account, message)?;
        let before = servers.insert(id.to_owned(), handle.clone());
        drop(servers);
        self.host.announce(Source::Codex, id);
        #[cfg(test)]
        self.host.step("codex reserved", Source::Codex, Some(id));
        let starting = Starting {
            runs: self.clone(),
            id: id.to_owned(),
            handle,
            rx: Some(rx),
            before,
        };
        Ok((starting, delivery))
    }

    async fn codex_spawn(
        self: &Arc<Self>,
        permit: &mut SpawnPermit<'_>,
        id: Option<&str>,
        cwd: Option<&str>,
        options: &SendOptions,
        account: Option<CodexAccount>,
        starting: Option<Starting>,
    ) -> Result<(String, Handle), InjectError> {
        if let Some(id) = id {
            permit.claim(Source::Codex, id).map_err(claim_refusal)?;
        }
        let cwd = session_workdir(&self.host.paths, cwd);
        // The thread request names the directory as a JSON string, which a
        // path that is not UTF-8 cannot be written as: refuse it before codex
        // is started.
        let Some(thread_cwd) = cwd.to_str() else {
            return Err(InjectError::message("the session's working directory is not valid UTF-8"));
        };
        let opened = match self
            .open_codex_thread(
                permit,
                &mcp::CodexOpenArgs {
                    id,
                    cwd: &cwd,
                    thread_cwd,
                    chat: options.chat,
                    permission: options.permission.as_deref(),
                    account: account.as_ref(),
                    #[cfg(test)]
                    emit_test_steps: true,
                },
            )
            .await
        {
            Ok(opened) => opened,
            Err(error) => {
                permit.unclaim();
                return Err(error);
            }
        };
        let mcp::OpenedCodexThread {
            sidecars,
            link,
            thread_id: id,
            result,
            mcp_lease,
            granular_supported,
        } = opened;
        let old = self.app_server_record(&id);
        let mut state = old.as_ref().and_then(|r| r.payload.codex.clone()).unwrap_or_default();
        for message in &mut state.queue {
            if message.request.take().is_some() {
                message.uncertain = true;
            }
        }
        state.cursor = link.at();
        state.granular_supported = granular_supported;
        state.pending_permissions.clear();
        state.active_mcp_calls.clear();
        self.cancel_stored_permissions(&id);
        // A freshly spawned app-server has no live in-progress turn on cold
        // start/resume (and `thread/resume` omits `thread.turns` via `excludeTurns`).
        state.active = None;
        driver_io::apply_reopened_settings(&mut state, &result);
        state.paused = state.queue.iter().any(|m| m.uncertain);
        state.interrupt_requested = false;
        let record = runs::RunRecord {
            run_id: new_uuid(),
            source: Source::Codex,
            session_id: id.clone(),
            cwd: Some(cwd.to_string_lossy().into()),
            cli_pid: link.claude_pid(),
            started_at: iso8601(SystemTime::now()),
            pid_token: {
                #[cfg(test)]
                {
                    if self.drop_pid_token_for_test.load(std::sync::atomic::Ordering::Relaxed) {
                        None
                    } else {
                        procs::start_token(link.claude_pid())
                    }
                }
                #[cfg(not(test))]
                {
                    procs::start_token(link.claude_pid())
                }
            },
            // Older binaries must adopt this as an opaque PID, never attach a
            // Claude stream-json driver to the Codex JSON-RPC socket.
            resident: false,
            shim: Some(sidecars.id().into()),
            payload: CodexRun {
                codex: Some(state),
                codex_account: account.as_ref().map(|account| account.id.clone()),
                chat: Some(options.chat),
                ..CodexRun::default()
            },
        };
        self.host.journal.add(record.clone());
        if let Some(old) = old {
            self.host.journal.remove(&old.run_id);
        }
        let handle = self.codex_attached(record, link, permit.lease(), starting, false, mcp::DriverMcp::new(mcp_lease, false));
        Ok((id, handle))
    }

    /// Drive `record`'s app server from here: on the channel `starting`
    /// reserved, with what was sent meanwhile waiting in it, or on a new one.
    pub(super) fn codex_attached(
        self: &Arc<Self>,
        record: runs::RunRecord<CodexRun>,
        link: shim::Link,
        lease: SessionLease,
        starting: Option<Starting>,
        adopted: bool,
        mcp: mcp::DriverMcp,
    ) -> Handle {
        // A finished legacy exec entry must not overwrite this driver's newer
        // finish time in the list snapshot after the session migrates.
        self.host.withdraw_run(Source::Codex, &record.session_id);
        let state = record.payload.codex.clone().unwrap_or_default();
        let (handle, rx) = match starting {
            Some(mut starting) => {
                let rx = starting.rx.take().expect("a reserved session is attached once");
                *starting.handle.shared.lock().unwrap_or_else(|e| e.into_inner()) = state.clone();
                (starting.handle.clone(), rx)
            }
            None => {
                let (tx, rx) = mpsc::unbounded_channel();
                let handle = Handle {
                    tx,
                    shared: Arc::new(Mutex::new(state.clone())),
                    account: record.payload.codex_account.clone(),
                    starting: Default::default(),
                    retire_signal: Arc::new(RetireSignal::new()),
                };
                (handle, rx)
            }
        };
        self.codex_servers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(record.session_id.clone(), handle.clone());
        #[cfg(test)]
        self.host.step("codex mapped", Source::Codex, Some(&record.session_id));
        let driver = Driver {
            runs: self.clone(),
            record,
            link,
            lease,
            state,
            shared: handle.shared.clone(),
            rx,
            replies: HashMap::new(),
            pending_since: Instant::now(),
            interrupt: None,
            stop_next: None,
            starting: handle.starting.clone(),
            retire_signal: handle.retire_signal.clone(),
            archive_reply: None,
            archive_since: Instant::now(),
            retiring: false,
            retire_wait: RETIRE_EXIT_WAIT,
            idle_since: None,
            idle_guard: droppen_provider::idle_exit::IdleChildGuard::new(adopted),
            last_subagent_warn: None,
            mcp,
            approvals: approval::DriverApprovals::new(adopted),
            inflight_turn_permission: None,
        };
        tokio::spawn(driver.run());
        handle
    }
}

/// A session reserved under the gate while its app server starts outside it
/// ([`CodexRuns::codex_deliver`]): its handle in the map, marked starting, with
/// what is sent meanwhile queued in its channel for the driver to take.
/// Dropped before it is attached (the start failed), it puts back what the map
/// held for the session before, and the messages queued on it are answered by
/// their channel closing.
pub(super) struct Starting {
    runs: Arc<CodexRuns>,
    id: String,
    pub(super) handle: Handle,
    /// The driver's end of the channel, until it is attached.
    pub(super) rx: Option<mpsc::UnboundedReceiver<Cmd>>,
    before: Option<Handle>,
}

impl Drop for Starting {
    fn drop(&mut self) {
        if self.rx.is_none() {
            return;
        }
        let mut servers = self.runs.codex_servers.lock().unwrap_or_else(|e| e.into_inner());
        // Only its own entry: an old process reported dead meanwhile is what
        // the session is now.
        if servers
            .get(&self.id)
            .is_some_and(|handle| Arc::ptr_eq(&handle.shared, &self.handle.shared))
        {
            match self.before.take() {
                Some(before) => servers.insert(self.id.clone(), before),
                None => servers.remove(&self.id),
            };
            // Let go before the announcement: readers of it take this lock.
            drop(servers);
            self.runs.host.announce(Source::Codex, &self.id);
        }
    }
}

/// End a live app-server so the session can be resumed under another account.
///
/// The reply comes back only once the old process is gone and its claim is
/// released, so the caller can spawn immediately; a driver that has already
/// lost its socket answers with a refusal rather than a promise.
pub(super) async fn retire(handle: &Handle) -> Result<(), InjectError> {
    let (reply, rx) = oneshot::channel();
    handle
        .tx
        .send(Cmd::Retire(reply))
        .map_err(|_| InjectError::message("Codex App Server disconnected"))?;
    rx.await
        .map_err(|_| InjectError::message("Codex App Server disconnected before shutting down"))?
}

/// What a send or an archive is told when its codex session cannot be claimed.
pub(super) fn claim_refusal(error: ClaimError) -> InjectError {
    match error {
        ClaimError::Busy { holder } => InjectError::message(busy_message(holder)),
        ClaimError::Io(e) => InjectError::Internal(e.to_string()),
    }
}
