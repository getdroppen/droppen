//! Per-session Codex App Server driver loop, RPC dispatch, and replay handling.

use super::*;

mod dispatch;
mod idle;

/// Stored-pick permission override for an in-flight `turn/start`, kept off the
/// queued [`Message`] so a refused RPC re-reads the store on retry.
pub(super) struct InflightTurnPermission {
    pub(super) request_id: String,
    pub(super) permission: String,
    pub(super) sandbox_policy: Value,
}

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
    /// Shared idle-retirement child-guard state (async guard re-arm, startup
    /// children, ceiling timer, and semaphore retry backoff).
    pub(super) idle_guard: droppen_provider::idle_exit::IdleChildGuard,
    /// Last timestamp a fail-closed subagent state-DB error warning was logged (60s rate limit).
    pub(super) last_subagent_warn: Option<Instant>,
    /// Process-scoped extra MCP lease and deferred refresh flag.
    pub(super) mcp: super::mcp::DriverMcp,
    /// Post-restart approval reconciliation state.
    pub(super) approvals: super::approval::DriverApprovals,
    /// Stored-pick permission override for the `turn/start` awaiting RPC ack.
    pub(super) inflight_turn_permission: Option<InflightTurnPermission>,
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
        *self.shared.lock().unwrap_or_else(|e| e.into_inner()) = self.state.clone();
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
        if !steer && self.idle_guard.needs_startup_capture() {
            let process_cache = self.runs.process_cache();
            let captured = droppen_provider::children::capture_startup_children(&process_cache, self.record.cli_pid).await;
            self.idle_guard.record_startup_children(captured);
        }
        let id = format!("{}:{}", if steer { "steer" } else { "start" }, self.state.queue[index].id);
        if !steer {
            match self.prepare_turn_permission(index) {
                Ok(override_perm) => {
                    self.inflight_turn_permission = override_perm.map(|(permission, sandbox_policy)| {
                        InflightTurnPermission { request_id: id.clone(), permission, sandbox_policy }
                    });
                }
                Err(reason) => {
                    self.inflight_turn_permission = None;
                    let dropped = self.state.queue.remove(index);
                    self.runs.host.note_receipt(Source::Codex, &self.record.session_id, &dropped.id, droppen_sessions::delivery::ReceiptStatus::Failed);
                    self.finish(Some(reason.clone()), false);
                    if let Some(reply) = self.replies.remove(&dropped.id) {
                        let _ = reply.send(QueueOutcome::Refused { reason });
                    }
                    self.checkpoint();
                    return Ok(());
                }
            }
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
        let delivery = self.state.queue[index].delivery.clone();
        let message_id = self.state.queue[index].id.clone();
        let outcome = self.write_turn_submission(index, steer, &id).await;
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
        self.maybe_reconcile_permissions().await;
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
                *self.starting.lock().unwrap_or_else(|e| e.into_inner()) = None;
                let reported = self.runs.host.redact(&error.to_string());
                if let Some(reply) = self.archive_reply.take() {
                    let _ = reply.send(Err(InjectError::message(reported.clone())));
                }
                for (_, reply) in self.replies.drain() {
                    let _ = reply.send(QueueOutcome::Unreachable);
                }
                self.state.paused = true;
                self.on_disconnect_permissions();
                self.finish(Some(reported), self.state.interrupt_requested);
                self.checkpoint();
                // Keep the claim while the process is alive, even if the socket
                // has failed: a replacement must never run beside an orphan.
                self.wait_disconnected_process().await;
                self.runs.codex_dead(self.record.clone());
                break;
            }
            if self.state.archived || self.retiring {
                break;
            }
            self.maybe_reconcile_permissions().await;
            while self.link.at() >= self.link.total()
                && self.state.archive_request.is_none()
                && self.state.active.is_none()
                && !self.state.paused
                && !self.state.queue.is_empty()
                && self.state.queue.iter().all(|q| q.request.is_none())
            {
                let res = match self.maybe_respawn_for_mcp().await {
                    Ok(()) => self.submit(0, false).await,
                    Err(error) => Err(error),
                };
                if let Err(error) = res {
                    self.state.paused = true;
                    self.finish(Some(error.to_string()), false);
                    self.checkpoint();
                    break;
                }
            }
            if self.state.archived || self.retiring {
                break;
            }
            self.refresh_idle_clock();
        }
    }

    /// Whether the line just read is new, rather than history an attach is
    /// replaying — the same boundary the push notification keeps, and for the
    /// same reason: a limit hit before this server existed is not news.
    pub(super) fn live(&self) -> bool {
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
        if self.archive_since.elapsed() > RPC_TIMEOUT {
            if let Some(reply) = self.archive_reply.take() {
                let _ = reply.send(Err(InjectError::message(
                    "Codex archive acknowledgement timed out; waiting for confirmation without retrying or accepting new messages",
                )));
                // Keep the persisted ID for a late reply or restart replay.
            }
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
                self.mcp.clear();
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
