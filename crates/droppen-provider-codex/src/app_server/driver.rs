//! Per-session Codex App Server driver loop, RPC dispatch, and replay handling.

use super::*;

pub(super) struct Driver {
    pub(super) runs: Arc<CodexRuns>,
    pub(super) record: runs::RunRecord<CodexRun>,
    pub(super) link: shim::Link,
    /// The session's claim. Dropped with the driver, except on
    /// [`Cmd::Retire`] — which hands the session straight to a replacement and
    /// so has to let go of the claim before it answers.
    pub(super) lease: SessionLease,
    pub(super) state: State,
    pub(super) shared: Arc<Mutex<State>>,
    pub(super) rx: mpsc::UnboundedReceiver<Cmd>,
    pub(super) replies: HashMap<String, oneshot::Sender<QueueOutcome>>,
    pub(super) pending_since: Instant,
    // Target turn (unknown until turn/started), time sent, escalation rung.
    pub(super) interrupt: Option<(Option<String>, Instant, u8)>,
    /// A Stop for a message that waits to start by itself, read before its
    /// `turn/start` went out: kept for that message's own start, whatever
    /// starts before it, and let go once the message no longer waits to start
    /// ([`Driver::waits_to_start`]).
    pub(super) stop_next: Option<String>,
    /// Its handle's [`Handle::starting`], which this driver clears once the
    /// message the start was for is in its queue.
    pub(super) starting: Arc<Mutex<Option<String>>>,
    /// Shared handle retirement phase signal (M1 + L10).
    pub(super) retire_signal: Arc<RetireSignal>,
    pub(super) archive_reply: Option<oneshot::Sender<Result<(), InjectError>>>,
    pub(super) archive_since: Instant,
    /// Set by [`Cmd::Retire`] or idle retirement: leave the loop without reporting a death.
    pub(super) retiring: bool,
    /// How long [`Cmd::Retire`] waits for the CLI to exit; a field rather than
    /// the constant so a test can drive the timeout in milliseconds.
    pub(super) retire_wait: Duration,
    /// When the Codex session became idle with no turn, queue, or pending RPC.
    pub(super) idle_since: Option<Instant>,
    /// Whether an async idle guard (subagent thread or non-MCP child) recently
    /// blocked retirement, so a full grace period runs once it clears.
    pub(super) was_blocked_by_async_guard: bool,
    /// Sorted PIDs of non-MCP children that last logged an idle-exit deferral.
    pub(super) last_child_block_pids: Option<Vec<u32>>,
    /// When this idle Codex resident was first continuously blocked solely by
    /// startup-era non-MCP child processes (N3 hard fallback ceiling).
    pub(super) child_block_since: Option<Instant>,
    /// Descendants already alive before the first turn; only these are eligible
    /// for the fallback ceiling (N3).
    pub(super) startup_children: Option<droppen_provider::children::StartupChildren>,
    /// Whether `startup_children` has been captured (or bypassed on adoption).
    pub(super) startup_children_captured: bool,
    /// Short retry deadline when all shared idle-retirement semaphore permits
    /// are busy (L12).
    pub(super) idle_retire_backoff: Option<tokio::time::Instant>,
    /// Last timestamp a fail-closed subagent state-DB error warning was logged (60s rate limit).
    pub(super) last_subagent_warn: Option<Instant>,
}

impl Driver {
    pub(super) fn checkpoint(&mut self) {
        // Every change to the state passes here, so a kept Stop is let go
        // here, once its message no longer waits to start by itself: it left
        // the queue, or the queue paused and it starts only when the user
        // says so.
        if self.stop_next.as_deref().is_some_and(|message| !self.waits_to_start(message)) {
            self.stop_next = None;
        }
        // The cursor only advances with the state it describes, in one DB row.
        self.state.cursor = self.link.at().max(self.state.cursor);
        self.record.payload.codex = Some(self.state.clone());
        self.runs.host.journal.add(self.record.clone());
        *self.shared.lock().unwrap() = self.state.clone();
    }

    fn running(&mut self) {
        self.state.injection = Some(Injection {
            state: InjectionRunState::Running,
            error: droppen_http::openapi_ext::Nullable(None),
            interrupted: false,
            started_at: iso8601(SystemTime::now()),
            finished_at: droppen_http::openapi_ext::Nullable(None),
        });
    }

    pub(super) fn finish(&mut self, error: Option<String>, interrupted: bool) {
        let started_at = self
            .state
            .injection
            .as_ref()
            .map(|i| i.started_at.clone())
            .unwrap_or_else(|| self.record.started_at.clone());
        self.state.injection = Some(Injection {
            state: if error.is_some() || interrupted {
                InjectionRunState::Failed
            } else {
                InjectionRunState::Ok
            },
            error: droppen_http::openapi_ext::Nullable(error),
            interrupted,
            started_at,
            finished_at: droppen_http::openapi_ext::Nullable(Some(iso8601(SystemTime::now()))),
        });
    }

    pub(super) async fn submit(&mut self, index: usize, steer: bool) -> Result<(), InjectError> {
        if !steer && !self.startup_children_captured {
            self.startup_children_captured = true;
            let process_cache = self.runs.process_cache();
            self.startup_children = droppen_provider::children::capture_startup_children(
                &process_cache,
                self.record.cli_pid,
            )
            .await;
        }
        let id = format!("{}:{}", if steer { "steer" } else { "start" }, self.state.queue[index].id);
        if !steer {
            self.running();
            // A Stop kept for a message is for that message's start: taken
            // when it starts, and left for it when another starts first.
            if self.stop_next.as_deref() == Some(self.state.queue[index].id.as_str()) {
                self.stop_next = None;
                self.state.interrupt_requested = true;
            }
        }
        self.state.queue[index].request = Some(id.clone());
        self.pending_since = Instant::now();
        self.checkpoint();
        let message = &self.state.queue[index];
        let delivery = message.delivery.clone();
        let message_id = message.id.clone();
        let thread_id = self.record.session_id.as_str();
        let outcome = if steer {
            let request = Request {
                id: &id,
                method: "turn/steer",
                params: TurnSteerParams {
                    thread_id,
                    expected_turn_id: self.state.active.as_deref(),
                    input: &message.params["input"],
                    client_user_message_id: &message.id,
                },
            };
            write(&mut self.link, &request).await
        } else {
            let request = Request {
                id: &id,
                method: "turn/start",
                params: TurnStartOnThread {
                    params: StoredParams(&message.params),
                    thread_id,
                    client_user_message_id: &message.id,
                },
            };
            write(&mut self.link, &request).await
        };
        if outcome.is_ok() {
            if let Some(delivery) = delivery {
                droppen_sessions::chat_delivery::record(
                    &self.runs.host.paths,
                    Source::Codex,
                    &self.record.session_id,
                    &message_id,
                    &delivery.text,
                    &delivery.images,
                    &delivery.files,
                );
            }
        }
        outcome
    }

    pub(super) async fn run(mut self) {
        if self.state.archived {
            self.close_archived().await;
            return;
        }
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        let mut policy_rx = droppen_provider::idle_exit::subscribe();
        self.refresh_idle_clock();
        loop {
            let idle_deadline = self.next_idle_deadline();
            let outcome = tokio::select! {
                output = self.link.recv() => match output {
                    Some(output) => self.output(output).await,
                    None => Err(InjectError::message("Codex App Server disconnected; undelivered messages remain in the session journal")),
                },
                cmd = self.rx.recv() => match cmd { Some(cmd) => self.command(cmd).await, None => break },
                Ok(()) = policy_rx.changed() => {
                    // Settings or pin state changed; recompute deadline on next
                    // iteration without resetting `idle_since`.
                    Ok(())
                }
                _ = async {
                    match idle_deadline {
                        Some(at) => tokio::time::sleep_until(at).await,
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    self.idle_shutdown().await;
                    Ok(())
                }
                _ = tick.tick() => self.tick().await,
            };
            if let Err(error) = outcome {
                // Its app server gone, this driver takes no more messages, the
                // one a start was for included: that is answered as lost below,
                // and the session no longer reads as starting.
                *self.starting.lock().unwrap() = None;
                let reported = self.runs.host.redact(&error.to_string());
                if let Some(reply) = self.archive_reply.take() {
                    let _ = reply.send(Err(InjectError::message(reported.clone())));
                }
                for (_, reply) in self.replies.drain() {
                    let _ = reply.send(QueueOutcome::Refused { reason: reported.clone() });
                }
                self.state.paused = true;
                self.finish(Some(reported), self.state.interrupt_requested);
                self.checkpoint();
                // Keep the claim while the process is alive, even if the socket
                // has failed: a replacement must never run beside an orphan.
                while procs::is_same_process(self.record.cli_pid, self.record.pid_token.as_deref()) {
                    match tokio::time::timeout(Duration::from_secs(2), self.rx.recv()).await {
                        Ok(Some(Cmd::Interrupt(_))) => self.link.kill_claude(libc::SIGTERM),
                        Ok(Some(Cmd::Deliver(_, _, reply))) => {
                            let _ = reply.send(Err(InjectError::message("Codex connection lost; restart the server to reattach")));
                        }
                        Ok(Some(Cmd::Archive(reply))) => {
                            let _ = reply.send(Err(InjectError::message(
                                "Codex connection lost; restart the server to reattach before archiving",
                            )));
                        }
                        Ok(Some(Cmd::Queue { reply, .. })) => {
                            let _ = reply.send(QueueOutcome::Unreachable);
                        }
                        Ok(Some(Cmd::Retire(reply))) => {
                            // The process is going anyway; the caller only needs
                            // to know it may not respawn yet.
                            let _ = reply.send(Err(InjectError::message("Codex connection lost; restart the server to reattach")));
                        }
                        Ok(None) => break,
                        Err(_) => {}
                    }
                }
                self.runs.codex_dead(self.record.clone());
                break;
            }
            if self.state.archived || self.retiring {
                break;
            }
            if self.link.at() >= self.link.total()
                && self.state.archive_request.is_none()
                && self.state.active.is_none()
                && !self.state.paused
                && !self.state.queue.is_empty()
                && self.state.queue.iter().all(|q| q.request.is_none())
            {
                if let Err(error) = self.submit(0, false).await {
                    self.state.paused = true;
                    self.finish(Some(error.to_string()), false);
                    self.checkpoint();
                }
            }
            self.refresh_idle_clock();
        }
    }

    /// Whether any synchronous driver state currently prevents idle exit.
    fn is_busy_for_idle(&self) -> bool {
        self.retiring
            || self.state.archived
            || self.state.archive_request.is_some()
            || self.state.active.is_some()
            || !self.state.queue.is_empty()
            || !self.replies.is_empty()
            || self.link.at() < self.link.total()
            || self.starting.lock().unwrap().is_some()
    }

    /// Keep `idle_since` aligned with the driver's synchronous busy state.
    fn refresh_idle_clock(&mut self) {
        if self.is_busy_for_idle() {
            self.idle_since = None;
            self.child_block_since = None;
            self.idle_retire_backoff = None;
        } else if self.idle_since.is_none() {
            self.idle_since = Some(Instant::now());
        }
    }

    /// Next wakeup time for the idle-exit timer.
    ///
    /// Wakes immediately on `policy_rx.changed()`, and caps idle sleeps at 30s
    /// when no env override is active so cross-process `config.db` edits take
    /// effect within ~30–60s without per-session SQLite polling (N5 + R3-E).
    fn next_idle_deadline(&self) -> Option<tokio::time::Instant> {
        if self.is_busy_for_idle() {
            return None;
        }
        let since = self.idle_since?;
        if let Some(backoff) = self.idle_retire_backoff {
            return Some(backoff);
        }
        match self.runs.effective_idle_grace(&self.record.session_id) {
            Some(after) => {
                let target = tokio::time::Instant::from_std(since + after);
                let capped = if !self.runs.has_idle_env_override() {
                    target.min(tokio::time::Instant::now() + droppen_provider::idle_exit::CROSS_PROCESS_CACHE_TTL)
                } else {
                    target
                };
                Some(capped)
            }
            None if !self.runs.is_idle_disabled_by_env() => {
                Some(tokio::time::Instant::now() + droppen_provider::idle_exit::CROSS_PROCESS_CACHE_TTL)
            }
            None => None,
        }
    }

    /// Gracefully retire an idle Codex app-server after its configured grace
    /// period, unless active subagent threads (fail-closed) or non-MCP
    /// descendant processes are still running.
    async fn idle_shutdown(&mut self) {
        self.idle_retire_backoff = None;
        if self.is_busy_for_idle() {
            self.idle_since = None;
            self.child_block_since = None;
            return;
        }
        let Some(after) = self.runs.effective_idle_grace(&self.record.session_id) else {
            return;
        };
        let since = *self.idle_since.get_or_insert_with(Instant::now);
        if since.elapsed() < after {
            return;
        }
        // L12 + R3-D: acquire the shared idle-retirement permit BEFORE running
        // async SQLite/TOML/ps probes so a large batch of idle sessions staggers
        // cleanly without a probe storm; dropped immediately if a guard blocks.
        let retire_permit = match self.runs.host.retire_semaphore().clone().try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => {
                self.idle_retire_backoff =
                    Some(tokio::time::Instant::now() + droppen_provider::idle_exit::retire_backoff(&self.record.session_id));
                return;
            }
        };
        match crate::sessions::codex::has_active_subagent_threads(&self.runs.host.paths, &self.record.session_id).await {
            Ok(true) => {
                self.child_block_since = None;
                self.was_blocked_by_async_guard = true;
                self.idle_since = Some(Instant::now());
                return;
            }
            Err(error) => {
                // H1: fail closed whenever Codex's state DB cannot be read or parsed.
                let should_warn = self
                    .last_subagent_warn
                    .is_none_or(|at| at.elapsed() >= Duration::from_secs(60));
                if should_warn {
                    self.last_subagent_warn = Some(Instant::now());
                    tracing::warn!(
                        session = %self.record.session_id,
                        %error,
                        "codex subagent state check failed; failing closed and keeping idle app-server alive"
                    );
                }
                self.child_block_since = None;
                self.was_blocked_by_async_guard = true;
                self.idle_since = Some(Instant::now());
                return;
            }
            Ok(false) => {}
        }
        let codex_toml = crate::sessions::codex::CodexHome::of(&self.runs.host.paths).config();
        let extra_specs = tokio::task::spawn_blocking(move || {
            droppen_provider::children::collect_mcp_specs_from_codex_toml(&codex_toml)
        })
        .await
        .unwrap_or_default();
        let mut json_files = Vec::new();
        if let Some(cwd) = self.record.cwd.as_deref() {
            json_files.push(Path::new(cwd).join(".mcp.json"));
        }
        let process_cache = self.runs.process_cache();
        match droppen_provider::children::list_non_mcp_descendants_since(
            &process_cache,
            self.record.cli_pid,
            json_files,
            &extra_specs,
            since,
        )
        .await
        {
            Ok(list) if list.is_empty() => {
                self.last_child_block_pids = None;
                self.child_block_since = None;
            }
            Ok(list) => {
                // N3: only pre-first-turn startup children are eligible for the
                // fallback ceiling; turn-spawned background commands are never
                // terminated by idle exit.
                let all_startup = self
                    .startup_children
                    .as_ref()
                    .is_some_and(|startup| startup.all_are_startup(&list));
                let ceiling_reached = if all_startup {
                    let blocked_since = *self.child_block_since.get_or_insert_with(Instant::now);
                    droppen_provider::idle_exit::child_block_max_hold()
                        .and_then(|cap| (blocked_since.elapsed() >= cap).then_some((cap, blocked_since.elapsed())))
                } else {
                    self.child_block_since = None;
                    None
                };
                let summary = list
                    .iter()
                    .map(|c| c.safe_label())
                    .collect::<Vec<_>>()
                    .join("; ");
                if let Some((cap, blocked_for)) = ceiling_reached {
                    tracing::warn!(
                        session = %self.record.session_id,
                        ?blocked_for,
                        children = %summary,
                        "idle startup child-block ceiling reached; retiring idle codex app-server"
                    );
                    self.runs.host.record_notice(
                        Source::Codex,
                        &self.record.session_id,
                        droppen_provider::children::format_child_ceiling_notice(cap, &summary),
                    );
                    self.was_blocked_by_async_guard = false;
                    self.last_child_block_pids = None;
                    self.child_block_since = None;
                } else {
                    let pids: Vec<u32> = list.iter().map(|c| c.pid).collect();
                    if self.last_child_block_pids.as_deref() != Some(pids.as_slice()) {
                        self.last_child_block_pids = Some(pids);
                        tracing::info!(
                            session = %self.record.session_id,
                            children = %summary,
                            "keeping idle codex app-server alive because non-MCP child processes are running"
                        );
                    }
                    self.was_blocked_by_async_guard = true;
                    self.idle_since = Some(Instant::now());
                    return;
                }
            }
            Err(()) => {
                // Fail closed when the process table cannot be read (never overridden by ceiling).
                self.child_block_since = None;
                self.was_blocked_by_async_guard = true;
                self.idle_since = Some(Instant::now());
                return;
            }
        }
        if self.was_blocked_by_async_guard {
            self.was_blocked_by_async_guard = false;
            self.idle_since = Some(Instant::now());
            return;
        }
        // Atomically claim retirement BEFORE closing stdin (M1 + L10): if any
        // command arrived while awaiting probes, keep the warm process; else
        // mark the handle `Retiring` and close `rx` so concurrent sends/archives
        // wait cleanly for lease release instead of landing in a closing inbox.
        // Drop `codex_servers` BEFORE calling `alerts.retired` so we never nest
        // `codex_servers -> tracker` against status polling (N1).
        {
            let _servers = self.runs.codex_servers.lock().unwrap();
            if !self.rx.is_empty() || self.is_busy_for_idle() {
                return;
            }
            self.retire_signal.set(RetirePhase::Retiring);
            self.rx.close();
        }
        if let Some(alerts) = self.runs.host.alerts.get() {
            alerts.retired(Source::Codex, &self.record.session_id);
        }
        // Explicitly answer any command that raced into `rx` right before close.
        while let Ok(cmd) = self.rx.try_recv() {
            match cmd {
                Cmd::Deliver(_, _, reply) => {
                    // Dropping `reply` triggers caller's `handle.is_retiring()` wait-and-retry path.
                    drop(reply);
                }
                Cmd::Archive(reply) => {
                    drop(reply);
                }
                Cmd::Retire(reply) => {
                    drop(reply);
                }
                Cmd::Queue { reply, .. } => {
                    let _ = reply.send(QueueOutcome::NoResident);
                }
                Cmd::Interrupt(_) => {}
            }
        }
        tracing::info!(
            session = %self.record.session_id,
            idle_for = ?since.elapsed(),
            "retiring an idle codex app-server"
        );
        if tokio::time::timeout(self.runs.close_grace(), self.link.close_stdin()).await.is_err() {
            tracing::warn!(
                session = %self.record.session_id,
                pid = self.record.cli_pid,
                "idle codex app-server did not accept stdin EOF; escalating to SIGTERM"
            );
        }
        let close_deadline = Instant::now() + self.runs.close_grace();
        while procs::is_same_process(self.record.cli_pid, self.record.pid_token.as_deref())
            && Instant::now() < close_deadline
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if procs::is_same_process(self.record.cli_pid, self.record.pid_token.as_deref()) {
            self.link.kill_claude(libc::SIGTERM);
            let term_deadline = Instant::now() + self.runs.retire_term_grace();
            while procs::is_same_process(self.record.cli_pid, self.record.pid_token.as_deref())
                && Instant::now() < term_deadline
            {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        let mut force_kill_waiters: Vec<super::ForceKillReply> = Vec::new();
        let mut force_kill_cleanup: Option<droppen_provider::ArchiveCleanup> = None;
        if procs::is_same_process(self.record.cli_pid, self.record.pid_token.as_deref()) {
            // Release the shared idle-retirement slot before parking in the
            // wedged-process watch loop so one stubborn process never starves
            // other sessions (L12).
            drop(retire_permit);
            // L10 + N2 + R3-A: mark `TimedOut` (refusing sends into closed
            // stdin) and emit `retire_timeout`, while STAYING ALIVE to keep
            // `self.lease` held until the wedged process actually exits (either
            // killed externally by the user or via explicit archive
            // `force_kill_timed_out`). Once gone, fall through to clean
            // `Retired` teardown so the session recovers without restarting the
            // server.
            self.retire_signal.set(RetirePhase::TimedOut);
            tracing::warn!(
                session = %self.record.session_id,
                pid = self.record.cli_pid,
                "idle codex app-server ignored SIGTERM (never sending SIGKILL automatically); keeping claim until it exits"
            );
            if let Some(alerts) = self.runs.host.alerts.get() {
                alerts.retire_timeout(
                    self.runs.host.paths.clone(),
                    Source::Codex,
                    self.record.session_id.clone(),
                    format!("Codex app-server (pid {}) ignored SIGTERM after idle retirement", self.record.cli_pid),
                );
            }
            let mut force_kill_rx = self.retire_signal.take_force_kill_rx();
            // R4-5: If the original record lacked a `pid_token`, snapshot the
            // currently observed start token once for watch-loop liveness ONLY
            // (never used to authorize SIGKILL — `is_same_process_strict` still
            // checks `self.record.pid_token`) so subsequent PID reuse breaks
            // out of the watch loop cleanly instead of wedging forever.
            let watch_token = self
                .record
                .pid_token
                .clone()
                .or_else(|| procs::start_token(self.record.cli_pid));
            while procs::is_same_process(self.record.cli_pid, watch_token.as_deref()) {
                tokio::select! {
                    maybe_reply = async {
                        match force_kill_rx.as_mut() {
                            Some(rx) => rx.recv().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        let Some(reply) = maybe_reply else {
                            force_kill_rx = None;
                            continue;
                        };
                        let cli_pid = self.record.cli_pid;
                        let process_cache = self.runs.process_cache();
                        // Snapshot main process basename and non-MCP children BEFORE signalling.
                        let main_label = process_cache
                            .fresh_snapshot()
                            .await
                            .and_then(|procs| {
                                procs
                                    .into_iter()
                                    .find(|p| p.pid == cli_pid)
                                    .map(|p| droppen_provider::children::child_label(cli_pid, &p.command))
                            })
                            .unwrap_or_else(|| format!("pid {cli_pid}: codex"));
                        let codex_toml = crate::sessions::codex::CodexHome::of(&self.runs.host.paths).config();
                        let extra_specs = tokio::task::spawn_blocking(move || {
                            droppen_provider::children::collect_mcp_specs_from_codex_toml(&codex_toml)
                        })
                        .await
                        .unwrap_or_default();
                        let mut json_files = Vec::new();
                        if let Some(cwd) = self.record.cwd.as_deref() {
                            json_files.push(Path::new(cwd).join(".mcp.json"));
                        }
                        let child_probe = droppen_provider::children::list_non_mcp_descendants(
                            &process_cache,
                            cli_pid,
                            json_files,
                            &extra_specs,
                        )
                        .await;

                        // R3-A #1: Strict fail-closed start-token verification
                        // immediately before SIGKILL. If missing or mismatched,
                        // refuse to kill.
                        if !procs::is_same_process_strict(cli_pid, self.record.pid_token.as_deref()) {
                            if !procs::is_same_process(cli_pid, watch_token.as_deref()) {
                                // Process exited or PID was already recycled by a stranger;
                                // do NOT signal, just complete teardown cleanly.
                                force_kill_waiters.push(reply);
                                break;
                            }
                            let msg = format!(
                                "Refusing to SIGKILL Codex process (pid {cli_pid}): start token is missing or cannot be verified; stop pid {cli_pid} manually or restart the server and retry"
                            );
                            tracing::error!(
                                session = %self.record.session_id,
                                pid = cli_pid,
                                "{msg}"
                            );
                            let _ = reply.send(Err(msg));
                            continue;
                        }

                        // R3-A #2: SIGKILL ONLY the main PID, NEVER the process group!
                        tracing::warn!(
                            session = %self.record.session_id,
                            pid = cli_pid,
                            process = %main_label,
                            "explicit archive force-killing timed-out codex app-server main pid (SIGKILL)"
                        );
                        // SAFETY: `cli_pid > 1` was strictly verified by `is_same_process_strict`
                        // immediately above; target ONLY the main PID (never a process group).
                        unsafe {
                            libc::kill(cli_pid as libc::pid_t, libc::SIGKILL);
                        }
                        let kill_deadline = Instant::now() + Duration::from_secs(3);
                        while procs::is_same_process(cli_pid, self.record.pid_token.as_deref())
                            && Instant::now() < kill_deadline
                        {
                            tokio::time::sleep(Duration::from_millis(25)).await;
                        }
                        if procs::is_same_process(cli_pid, self.record.pid_token.as_deref()) {
                            let _ = reply.send(Err(format!(
                                "Codex process (pid {cli_pid}) did not exit after SIGKILL"
                            )));
                            continue;
                        }

                        // R3-A #2 + R4-2: Children follow #773's triple-verified
                        // SIGTERM cleanup and honest terminated/surviving reporting.
                        // If the process table could not be read before SIGKILL,
                        // report the unknown child state explicitly rather than
                        // claiming zero surviving children.
                        let (terminated_children, surviving_children) = match child_probe {
                            Ok(child_targets) => {
                                let outcome = droppen_provider::children::terminate_verified_children(
                                    &process_cache,
                                    cli_pid,
                                    &child_targets,
                                    droppen_provider::children::CHILD_TERM_GRACE,
                                    |pid| {
                                        // SAFETY: `terminate_verified_children` triple-verified
                                        // `(pgid, start_token, command)` before calling this closure.
                                        unsafe {
                                            libc::kill(pid as libc::pid_t, libc::SIGTERM);
                                        }
                                    },
                                )
                                .await;
                                (outcome.terminated, outcome.surviving)
                            }
                            Err(()) => {
                                tracing::warn!(
                                    session = %self.record.session_id,
                                    pid = cli_pid,
                                    "process table unavailable during timed-out Codex archive cleanup; reporting child status as unknown"
                                );
                                (Vec::new(), vec!["unknown (process table unavailable)".to_string()])
                            }
                        };
                        force_kill_cleanup = Some(droppen_provider::ArchiveCleanup {
                            cancelled_scheduled_tasks: Vec::new(),
                            terminated_children,
                            surviving_children,
                            force_killed: Some(main_label),
                        });
                        force_kill_waiters.push(reply);
                        break;
                    }
                    _ = tokio::time::sleep(Duration::from_millis(200)) => {}
                }
            }
        }
        self.retiring = true;
        self.runs.host.journal.remove(&self.record.run_id);
        self.runs.host.withdraw_run(Source::Codex, &self.record.session_id);
        self.runs.remove_mcp_config(self.record.shim.as_deref());
        // Release lease BEFORE removing the handle and signalling `Retired` so
        // waiting concurrent sends/archives see zero `ClaimError::Busy` window.
        self.lease.release();
        {
            let mut servers = self.runs.codex_servers.lock().unwrap();
            if servers
                .get(&self.record.session_id)
                .is_some_and(|handle| Arc::ptr_eq(&handle.shared, &self.shared))
            {
                servers.remove(&self.record.session_id);
            }
        }
        self.retire_signal.set(RetirePhase::Retired);
        let cleanup_reply = force_kill_cleanup.unwrap_or_default();
        for reply in force_kill_waiters {
            let _ = reply.send(Ok(cleanup_reply.clone()));
        }
        self.runs.host.announce(Source::Codex, &self.record.session_id);
    }

    pub(super) async fn command(&mut self, cmd: Cmd) -> Result<(), InjectError> {
        match cmd {
            Cmd::Archive(reply) => {
                if self.state.active.is_some() || !self.state.queue.is_empty() {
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
                let mut starting = self.starting.lock().unwrap();
                if starting.as_deref() == Some(id.as_str()) {
                    *starting = None;
                }
            }
            Cmd::Retire(reply) => {
                if self.state.active.is_some() || !self.state.queue.is_empty() || self.state.archive_request.is_some() {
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
                self.runs.remove_mcp_config(self.record.shim.as_deref());
                // Only its own entry: the send that retires it has put the
                // session's next app server, still starting, in its place.
                {
                    let mut servers = self.runs.codex_servers.lock().unwrap();
                    if servers.get(&self.record.session_id).is_some_and(|handle| Arc::ptr_eq(&handle.shared, &self.shared)) {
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
                        && ["model", "effort", "sandboxPolicy"].iter().any(|key| {
                            self.state.queue[index].params.get(*key).is_some_and(|wanted| {
                                if *key == "sandboxPolicy" {
                                    self.state.settings[*key]["type"] != wanted["type"]
                                } else {
                                    self.state.settings.get(*key) != Some(wanted)
                                }
                            })
                        })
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
                    self.state.paused = false;
                    self.replies.insert(id, reply);
                    self.submit(index, busy).await?;
                }
            }
        }
        Ok(())
    }

    pub(super) async fn output(&mut self, output: shim::Output) -> Result<(), InjectError> {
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
            return reject_request(&mut self.link, &value).await;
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
            let request = self.state.queue[index].request.take().unwrap();
            let qid = self.state.queue[index].id.clone();
            let outcome = if let Some(error) = value.get("error") {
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
                self.runs
                    .host.note_receipt(Source::Codex, &self.record.session_id, &sent.id, droppen_sessions::delivery::ReceiptStatus::Sent);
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
                    for key in ["model", "effort", "sandboxPolicy"] {
                        if let Some(v) = sent.params.get(key) {
                            self.state.settings[key] = v.clone();
                        }
                    }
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
            Some("turn/completed") => {
                let turn = &value["params"]["turn"];
                if self.state.active.as_deref().is_none_or(|active| Some(active) == turn["id"].as_str()) {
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

    /// Whether the line just read is new, rather than history an attach is
    /// replaying — the same boundary the push notification keeps, and for the
    /// same reason: a limit hit before this server existed is not news.
    fn live(&self) -> bool {
        self.link.at() > self.link.total()
    }

    /// The account and model this process runs, as the limit log names them.
    fn limit_subject(&self) -> (String, Option<String>) {
        (
            droppen_accounts::rest::account_key(self.record.payload.codex_account.as_deref(), AccountProvider::Codex),
            self.state.settings.get("model").and_then(Value::as_str).map(str::to_owned),
        )
    }

    /// A turn that completed: the login it ran on took its credential, so a
    /// refused-credential rest on it is over. Codex has no reading to heal its
    /// local login the way claude's heals ([`droppen_accounts::local_login`]);
    /// this is how a `signed_out` codex login comes back.
    fn note_turn_completed(&self) {
        if !self.live() {
            return;
        }
        let (account_id, _) = self.limit_subject();
        self.runs.host.credential_accepted(&account_id, &self.record.session_id);
    }

    /// Record a failed turn whose error is an account limit. Recording only:
    /// the queue pauses exactly as it did before.
    fn note_turn_error(&self, error: &Value) {
        if !self.live() {
            return;
        }
        let (account_id, model) = self.limit_subject();
        let Some(verdict) = droppen_accounts::limits::read_codex_turn_error(error) else {
            return;
        };
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .or_else(|| error.as_str())
            .unwrap_or_default()
            .to_string();
        self.runs.host.record_limit(droppen_accounts::rest::Observation {
            account_id,
            session_id: Some(self.record.session_id.clone()),
            source: "codex:turn",
            model,
            verdict,
            raw: error.to_string(),
            reason: message,
            may_rest: true,
        });
    }

    /// Record an `account/rateLimits/updated` that says a limit was reached.
    ///
    /// Most of these are readings — codex sends one after every response — and
    /// are not events. One with a full window, or a limit or spend control
    /// reached, is; it rests the account only when it says until when.
    fn note_rate_limits(&self, params: &Value) {
        if !self.live() {
            return;
        }
        let Some(verdict) = droppen_accounts::limits::read_codex_rate_limits(params) else {
            return;
        };
        let (account_id, model) = self.limit_subject();
        let may_rest = verdict.until_ms.is_some();
        let reason = params
            .pointer("/rateLimits/rateLimitReachedType")
            .and_then(Value::as_str)
            .map(|kind| format!("codex rate limits: {kind}"))
            .unwrap_or_else(|| "codex rate limits: a window is at 100%".to_string());
        self.runs.host.record_limit(droppen_accounts::rest::Observation {
            account_id,
            session_id: Some(self.record.session_id.clone()),
            source: "codex:rate_limits",
            model,
            verdict,
            raw: params.to_string(),
            reason,
            may_rest,
        });
    }

    pub(super) async fn tick(&mut self) -> Result<(), InjectError> {
        if self.archive_reply.is_some() && self.archive_since.elapsed() > RPC_TIMEOUT {
            let _ = self.archive_reply.take().unwrap().send(Err(InjectError::message(
                "Codex archive acknowledgement timed out; waiting for confirmation without retrying or accepting new messages",
            )));
            // Keep the persisted ID for a late reply or restart replay.
        }
        if self.link.at() >= self.link.total() {
            self.send_interrupt().await?;
        }
        if !self.state.paused && self.state.queue.iter().any(|q| q.request.is_some()) && self.pending_since.elapsed() > RPC_TIMEOUT {
            self.state.paused = true;
            for (_, reply) in self.replies.drain() {
                let _ = reply.send(QueueOutcome::Unreachable);
            }
            // Keep the request IDs for late acknowledgements/replay. Never resend.
            if self.state.active.is_none() {
                self.finish(
                    Some("Codex delivery acknowledgement timed out; message retained without automatic retry".into()),
                    false,
                );
            }
            self.checkpoint();
        }
        if let Some((turn, at, rung)) = &self.interrupt {
            let patience = if *rung == 0 { RPC_TIMEOUT } else { self.runs.host.interrupt_step };
            let still_target = self.state.active == *turn && (turn.is_some() || self.state.queue.iter().any(|q| q.request.is_some()));
            if at.elapsed() > patience && still_target {
                // A CLI wedged before announcing a turn is cancellable too.
                self.link.kill_claude(if *rung == 0 { libc::SIGTERM } else { libc::SIGKILL });
                self.interrupt = Some((turn.clone(), Instant::now(), 1));
            }
        }
        Ok(())
    }

    async fn close_archived(&mut self) {
        // Closing this per-session server is safe only after archive succeeds.
        // Keep its archived checkpoint if EOF cannot be sent, for next boot.
        match tokio::time::timeout(RPC_TIMEOUT, self.link.close_stdin()).await {
            Ok(Ok(())) => {
                self.runs.host.journal.remove(&self.record.run_id);
                self.runs.remove_mcp_config(self.record.shim.as_deref());
            }
            _ => tracing::warn!(session = %self.record.session_id, "archived Codex server could not be closed; keeping its cleanup record"),
        }
    }

    /// Whether `stop` names the turn running, or the one being started: the
    /// turn by its id, or the turn a message's start started or is starting.
    fn stops_running(&self, stop: &Stop) -> bool {
        match stop {
            Stop::Turn(turn) => self.state.active.as_deref() == Some(turn.as_str()),
            Stop::Message(message) => {
                let its_start =
                    |queued: &Message| &queued.id == message && queued.request.as_deref().is_some_and(|request| request.starts_with("start:"));
                (self.state.active.is_some() && self.state.active_message.as_ref() == Some(message)) || self.state.queue.iter().any(its_start)
            }
        }
    }

    /// The turn in flight, by what a Stop names it: the one running, or the
    /// one a `turn/start` on its way is starting.
    fn turn_in_flight(&self) -> Option<Stop> {
        if let Some(turn) = &self.state.active {
            return Some(Stop::Turn(turn.clone()));
        }
        self.state
            .queue
            .iter()
            .find(|queued| queued.request.as_deref().is_some_and(|request| request.starts_with("start:")))
            .map(|queued| Stop::Message(queued.id.clone()))
    }

    /// Whether `message` waits to start by itself: it is queued, and the queue
    /// is not paused, so this driver starts it in its turn.
    fn waits_to_start(&self, message: &str) -> bool {
        !self.state.paused && self.state.queue.iter().any(|queued| queued.id == message)
    }

    async fn send_interrupt(&mut self) -> Result<(), InjectError> {
        let waiting_for_id = self.interrupt.as_ref().is_some_and(|(turn, _, rung)| turn.is_none() && *rung == 0);
        if self.state.interrupt_requested && (self.interrupt.is_none() || waiting_for_id) && self.link.at() >= self.link.total() {
            if let Some(turn) = self.state.active.clone() {
                let id = new_uuid();
                self.interrupt = Some((Some(turn.clone()), Instant::now(), 0));
                let request = Request {
                    id: &id,
                    method: "turn/interrupt",
                    params: TurnInterruptParams {
                        thread_id: &self.record.session_id,
                        turn_id: &turn,
                    },
                };
                write(&mut self.link, &request).await?;
            } else if self.interrupt.is_none() && self.state.queue.iter().any(|q| q.request.is_some()) {
                self.interrupt = Some((None, Instant::now(), 0));
            }
        }
        Ok(())
    }
}
