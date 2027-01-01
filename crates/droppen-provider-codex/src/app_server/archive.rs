//! Archiving and unarchiving a Codex session, through its app server or the `codex` CLI.

use super::*;

impl CodexRuns {
    /// A loaded thread's writer owns its archive operation too. A separate
    /// `codex archive` cannot acquire that writer lock, even between turns.
    pub(crate) async fn archive_codex(self: &Arc<Self>, gate: &SpawnGate, id: &str) -> Result<droppen_provider::ArchiveCleanup, String> {
        let mut cleanup = droppen_provider::ArchiveCleanup::default();
        for attempt in 0..4 {
            // Match delivery's gate: no new resident or accepted message can slip
            // between selecting the archive path and committing its result.
            let mut permit = gate.permit().await;
            if let Some(handle) = self.codex_handle(id) {
                if handle.is_retiring() {
                    drop(permit);
                    if handle.wait_retired().await == RetirePhase::TimedOut {
                        // Explicit archive of a wedged (`TimedOut`) process:
                        // strictly verify process identity, SIGKILL ONLY the
                        // main PID, and clean up children via triple-verified
                        // SIGTERM (N2 + R3-A).
                        cleanup = handle.force_kill_timed_out().await?;
                    }
                    continue;
                }
                // Refused at once rather than waited for: the start goes on outside
                // the gate, and waiting for it here would hold the gate as long.
                if handle.starting() {
                    return Err("Codex is still starting this session; archive it once it has answered".into());
                }
                {
                    let state = handle.shared.lock().unwrap_or_else(|e| e.into_inner());
                    if state.archived {
                        return Ok(cleanup);
                    }
                    if !state.queue.is_empty() {
                        return Err("Codex has queued messages; send or remove them before archiving".into());
                    }
                    if !state.pending_permissions.is_empty() {
                        return Err("Codex is waiting on a permission prompt; answer or stop it before archiving".into());
                    }
                }
                if handle.alive() {
                    let (reply, rx) = oneshot::channel();
                    if handle.tx.send(Cmd::Archive(reply)).is_err() {
                        drop(permit);
                        if attempt < 3 && handle.is_retiring() {
                            if handle.wait_retired().await == RetirePhase::TimedOut {
                                cleanup = handle.force_kill_timed_out().await?;
                            }
                            continue;
                        }
                        return Err("Codex App Server disconnected".into());
                    }
                    // The live driver owns the session now; release the global
                    // SpawnGate before waiting up to RPC_TIMEOUT on the reply.
                    drop(permit);
                    match rx.await {
                        Ok(result) => return result.map(|()| cleanup).map_err(|error| error.to_string()),
                        Err(_) if attempt < 3 && handle.is_retiring() => {
                            if handle.wait_retired().await == RetirePhase::TimedOut {
                                cleanup = handle.force_kill_timed_out().await?;
                            }
                            continue;
                        }
                        Err(_) => {
                            return Err("Codex App Server disconnected before confirming archive".into());
                        }
                    }
                }
            }
            // Includes legacy or unreachable residents and other server instances.
            permit.claim(Source::Codex, id).map_err(|error| claim_refusal(error).to_string())?;
            // Reserve the session slot while the gate is still held so concurrent
            // `codex_deliver` calls see `archive_request` immediately rather than
            // starting a new handle after we release the global gate.
            let (tx, rx) = mpsc::unbounded_channel();
            drop(rx);
            let placeholder = Handle {
                tx,
                shared: Arc::new(Mutex::new(State {
                    archive_request: Some("offline-archive".into()),
                    ..Default::default()
                })),
                account: None,
                starting: Default::default(),
                retire_signal: Arc::new(RetireSignal::new()),
            };
            let previous = self
                .codex_servers
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(id.into(), placeholder.clone());
            struct ArchiveGuard<'a> {
                runs: &'a CodexRuns,
                id: String,
                previous: Option<Handle>,
                committed: bool,
            }
            impl Drop for ArchiveGuard<'_> {
                fn drop(&mut self) {
                    if !self.committed {
                        let mut servers = self.runs.codex_servers.lock().unwrap_or_else(|e| e.into_inner());
                        match self.previous.take() {
                            Some(prev) => {
                                servers.insert(self.id.clone(), prev);
                            }
                            None => {
                                servers.remove(&self.id);
                            }
                        }
                    }
                }
            }
            let mut guard = ArchiveGuard {
                runs: self,
                id: id.into(),
                previous,
                committed: false,
            };
            // Release the global SpawnGate while keeping the per-session claim for
            // the `codex archive` subprocess.
            permit.ungate();
            #[cfg(test)]
            self.host.step("codex archive", Source::Codex, Some(id));
            archive_codex_session(&permit, &self.host.paths, id).await?;
            {
                let mut state = placeholder.shared.lock().unwrap_or_else(|e| e.into_inner());
                state.archive_request = None;
                state.archived = true;
            }
            guard.committed = true;
            for record in self
                .host
                .journal
                .read()
                .into_iter()
                .filter(|r| r.source == Source::Codex && r.session_id == id)
            {
                self.remove_mcp_config(record.shim.as_deref());
                self.host.journal.remove(&record.run_id);
            }
            return Ok(cleanup);
        }
        Err("Codex App Server retired before confirming archive".into())
    }

    /// Restore an archived Codex thread through `codex unarchive` and clear any
    /// archived placeholder handle so subsequent sends can attach cleanly.
    pub(crate) async fn unarchive_codex(self: &Arc<Self>, gate: &SpawnGate, id: &str) -> Result<(), String> {
        let mut permit = gate.permit().await;
        if let Some(handle) = self.codex_handle(id) {
            if handle.alive() {
                return Err("Codex session is already active".into());
            }
        }
        permit.claim(Source::Codex, id).map_err(|error| claim_refusal(error).to_string())?;
        if !crate::sessions::codex::is_codex_archived(&self.host.paths, id).await {
            return Err("Codex session is not archived".into());
        }
        if crate::sessions::codex::find_codex_session(&self.host.paths, id).await.is_some() {
            return Err("Codex session is already active".into());
        }
        if let Some(picks) = self.host.picks.get() {
            picks.clear_permission(Source::Codex, id);
        }
        permit.ungate();
        unarchive_codex_session(&permit, &self.host.paths, id).await?;
        self.codex_servers.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
        Ok(())
    }
}

const CODEX_ARCHIVE_TIMEOUT: Duration = Duration::from_secs(15);

/// Archive an unloaded Codex session. Loaded sessions must go through
/// `CodexRuns::archive_codex`, which routes to their owning App Server.
///
/// `codex archive` writes the session, so it is started only under a permit
/// that holds the gate and the session's claim.
async fn archive_codex_session(_permit: &SpawnPermit<'_>, paths: &Arc<droppen_instance::paths::Paths>, id: &str) -> Result<(), String> {
    run_codex_archive_cli(paths, "archive", id).await
}

async fn unarchive_codex_session(_permit: &SpawnPermit<'_>, paths: &Arc<droppen_instance::paths::Paths>, id: &str) -> Result<(), String> {
    run_codex_archive_cli(paths, "unarchive", id).await
}

async fn run_codex_archive_cli(paths: &Arc<droppen_instance::paths::Paths>, subcommand: &str, id: &str) -> Result<(), String> {
    crate::sessions::purge::run_codex_cli(paths, &[subcommand, id], CODEX_ARCHIVE_TIMEOUT, 2).await
}
