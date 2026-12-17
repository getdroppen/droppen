//! Idle-exit clock, grace deadline, and graceful retirement for [`super::Driver`].

use std::sync::Arc;
use std::time::{Duration, Instant};

use droppen_base::procs;
use droppen_provider::common::QueueOutcome;
use droppen_provider::PermissionOutcome;
use droppen_sessions::Source;

use super::super::{Cmd, RetirePhase};
use super::Driver;

impl Driver {
    /// Whether any synchronous driver state currently prevents idle exit.
    pub(in crate::app_server) fn is_busy_for_idle(&self) -> bool {
        self.retiring
            || self.state.archived
            || self.state.archive_request.is_some()
            || self.state.active.is_some()
            || !self.state.queue.is_empty()
            || !self.state.pending_permissions.is_empty()
            || !self.replies.is_empty()
            || self.link.at() < self.link.total()
            || self.starting.lock().unwrap_or_else(|e| e.into_inner()).is_some()
    }

    /// Keep `idle_since` aligned with the driver's synchronous busy state.
    pub(super) fn refresh_idle_clock(&mut self) {
        if self.is_busy_for_idle() {
            self.idle_since = None;
            self.idle_guard.on_busy();
            self.mcp.blocked_until = None;
        } else if self.idle_since.is_none() {
            self.idle_since = Some(Instant::now());
        }
    }

    /// Next wakeup time for the idle-exit timer.
    ///
    /// Wakes immediately on `policy_rx.changed()`, and caps idle sleeps at 30s
    /// when no env override is active so cross-process `config.db` edits take
    /// effect within ~30–60s without per-session SQLite polling (N5 + R3-E).
    pub(super) fn next_idle_deadline(&self) -> Option<tokio::time::Instant> {
        if self.is_busy_for_idle() {
            return None;
        }
        self.mcp_idle_deadline(self.idle_since?)
    }

    /// Gracefully retire an idle Codex app-server after its configured grace
    /// period (or immediately when an extra MCP refresh is due), unless active
    /// subagent threads (fail-closed) or non-MCP descendant processes are still
    /// running.
    pub(super) async fn idle_shutdown(&mut self) {
        self.idle_guard.clear_backoff();
        if self.is_busy_for_idle() {
            self.idle_since = None;
            self.idle_guard.clear_child_block();
            return;
        }
        let since = *self.idle_since.get_or_insert_with(Instant::now);
        let ignore_grace = self.mcp_ignore_grace();
        if !ignore_grace {
            let Some(after) = self.runs.effective_idle_grace(&self.record.session_id) else {
                return;
            };
            if since.elapsed() < after {
                return;
            }
        }
        // L12 + R3-D: acquire the shared idle-retirement permit BEFORE running
        // async SQLite/TOML/ps probes so a large batch of idle sessions staggers
        // cleanly without a probe storm; dropped immediately if a guard blocks.
        let Some(retire_permit) = self.idle_guard.try_acquire_retire_permit(&self.runs.host, &self.record.session_id) else {
            return;
        };
        match crate::sessions::codex::has_active_subagent_threads(&self.runs.host.paths, &self.record.session_id).await {
            Ok(true) => {
                self.idle_guard.note_async_guard_blocked();
                self.idle_since = Some(Instant::now());
                self.note_mcp_retire_blocked();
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
                self.idle_guard.note_async_guard_blocked();
                self.idle_since = Some(Instant::now());
                self.note_mcp_retire_blocked();
                return;
            }
            Ok(false) => {}
        }
        let descendants = if ignore_grace {
            self.codex_non_mcp_descendants().await
        } else {
            self.codex_non_mcp_descendants_since(since).await
        };
        let session_id = self.record.session_id.clone();
        if !self.idle_guard.check_children(
            descendants,
            droppen_provider::idle_exit::child_block_max_hold(),
            "codex app-server",
            &session_id,
            |notice| self.runs.host.record_notice(Source::Codex, &session_id, notice),
        ) {
            self.idle_since = Some(Instant::now());
            self.note_mcp_retire_blocked();
            return;
        }
        // Atomically claim retirement BEFORE closing stdin (M1 + L10): if any
        // command arrived while awaiting probes, keep the warm process; else
        // mark the handle `Retiring` and close `rx` so concurrent sends/archives
        // wait cleanly for lease release instead of landing in a closing inbox.
        // Drop `codex_servers` BEFORE calling `alerts.retired` so we never nest
        // `codex_servers -> tracker` against status polling (N1).
        {
            let _servers = self.runs.codex_servers.lock().unwrap_or_else(|e| e.into_inner());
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
                Cmd::Interrupt(_) | Cmd::RefreshMcp => {}
                Cmd::RespondPermission { respond, .. } => {
                    let _ = respond.send(PermissionOutcome::NoResident);
                }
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
        let mut force_kill_waiters: Vec<super::super::ForceKillReply> = Vec::new();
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
                        let child_probe = self.codex_non_mcp_descendants().await;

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
        self.mcp.clear();
        self.runs.remove_mcp_config(self.record.shim.as_deref());
        // Release lease BEFORE removing the handle and signalling `Retired` so
        // waiting concurrent sends/archives see zero `ClaimError::Busy` window.
        self.lease.release();
        {
            let mut servers = self.runs.codex_servers.lock().unwrap_or_else(|e| e.into_inner());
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
}
