//! Archiving a session for [`ClaudeCode`]: retiring its resident through the driver, then writing the archive marker
//! and clearing what the session left behind.

use super::*;

/// Wait for an accepted `Cmd::Retire { reason: Archive }` to finish tearing
/// down the resident, then write the archive marker and clean up session state.
async fn finish_retire_and_archive(
    runs: &ClaudeCodeRuns,
    gate: &SpawnGate,
    id: &str,
    done_rx: tokio::sync::oneshot::Receiver<Result<droppen_provider::ArchiveCleanup, droppen_provider::ArchiveRefusal>>,
) -> Result<droppen_provider::ArchiveCleanup, droppen_provider::ArchiveRefusal> {
    let wait = runs.close_grace + runs.retire_term_grace + Duration::from_secs(5);
    let cleanup = match tokio::time::timeout(wait, done_rx).await {
        Ok(Ok(Ok(report))) => report,
        Ok(Ok(Err(refusal))) => return Err(refusal),
        // Driver dropped before replying: process is already gone.
        Ok(Err(_)) => droppen_provider::ArchiveCleanup::default(),
        Err(_) => {
            return Err(droppen_provider::ArchiveRefusal::Other(
                "Claude session did not stop in time to archive".to_string(),
            ));
        }
    };
    finalize_claude_archive(runs, gate, id).await?;
    Ok(cleanup)
}

/// Acquire `gate`, verify no replacement resident started for `id`, write the
/// Claude archive marker, and clean up MCP configs, stored permission picks,
/// notices, and chat delivery rows.
async fn finalize_claude_archive(runs: &ClaudeCodeRuns, gate: &SpawnGate, id: &str) -> Result<(), droppen_provider::ArchiveRefusal> {
    let _permit = gate.permit().await;
    if runs.residents.lock().expect("residents poisoned").contains_key(id) {
        return Err(droppen_provider::ArchiveRefusal::Busy(ARCHIVE_BUSY_ERR.to_string()));
    }
    crate::sessions::claude::archive::archive_claude_session(&runs.host.paths, id)
        .await
        .map_err(|_| droppen_provider::ArchiveRefusal::Other("archive failed".to_string()))?;
    for record in runs
        .host
        .journal
        .read()
        .into_iter()
        .filter(|r| r.source == Source::Claude && r.session_id == id)
    {
        runs.remove_mcp_config(record.shim.as_deref());
    }
    // Legacy cleanup for residents started under an older build that
    // keyed Claude MCP configs by session id.
    let _ = std::fs::remove_file(runs.mcp_configs_dir.join(format!("claude-{id}.json")));
    // Also clear stored permission pick, notices, and chat delivery rows inside
    // the detached completion path so a mid-retirement caller disconnect never
    // leaves stale mode picks or delivery state behind (idempotent with callers).
    if let Some(picks) = runs.host.picks.get() {
        picks.clear_permission(Source::Claude, id);
    }
    runs.host.clear_notices(Source::Claude, id);
    droppen_sessions::chat_delivery::prune_session(&runs.host.paths, Source::Claude, id);
    runs.host.refresh_list();
    Ok(())
}

impl ClaudeCode {
    /// Whether this server holds a resident for session `id`.
    pub(super) fn holds(&self, id: &str) -> bool {
        self.runs.residents.lock().expect("residents poisoned").contains_key(id)
    }

    /// Shared implementation backing both [`Run::archive`] and
    /// [`Run::archive_checked`].
    pub(super) async fn archive_inner(
        &self,
        gate: &SpawnGate,
        id: &str,
    ) -> Result<droppen_provider::ArchiveCleanup, droppen_provider::ArchiveRefusal> {
        let permit = gate.permit().await;
        let retiring = {
            let mut residents = self.runs.residents.lock().expect("residents poisoned");
            match residents.get(id) {
                Some(handle) => {
                    let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
                    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
                    if handle
                        .tx
                        .send(Cmd::Retire {
                            reason: RetireReason::Archive,
                            ack: Some(ack_tx),
                            done: Some(done_tx),
                        })
                        .is_ok()
                    {
                        #[cfg(any(test, feature = "test-support"))]
                        self.runs.note_archive_retire_sent();
                        Some((ack_rx, done_rx))
                    } else {
                        // Driver receiver already closed/dropped; clear stale
                        // debris entry (mirrors `post_to_existing`).
                        residents.remove(id);
                        None
                    }
                }
                None => None,
            }
        };
        drop(permit);
        let Some((mut ack_rx, done_rx)) = retiring else {
            finalize_claude_archive(&self.runs, gate, id).await?;
            return Ok(droppen_provider::ArchiveCleanup::default());
        };
        if let Some(gate_arc) = self.runs.host.spawn_gate() {
            let runs = self.runs.clone();
            let id_owned = id.to_string();
            let (mut result_tx, result_rx) = tokio::sync::oneshot::channel();
            tokio::spawn(async move {
                let ack_outcome = tokio::select! {
                    biased;
                    res = &mut ack_rx => Some(res),
                    _ = tokio::time::sleep(ARCHIVE_ACK_TIMEOUT) => None,
                    _ = result_tx.closed() => None,
                };
                let accepted = match ack_outcome {
                    Some(Ok(Ok(()))) => true,
                    Some(Ok(Err(refusal))) => {
                        let _ = result_tx.send(Err(refusal));
                        return;
                    }
                    // Driver dropped before replying: process is already gone;
                    // proceed only if the caller is still waiting.
                    Some(Err(_)) => !result_tx.is_closed(),
                    None => {
                        #[cfg(any(test, feature = "test-support"))]
                        if let Some((entered, release)) = runs.take_archive_before_ack_close_pause() {
                            let _ = entered.send(());
                            let _ = release.await;
                        }
                        // Linearize with the driver's `ack_tx.send(Ok(()))`:
                        // either `close()` wins (driver sees closed ack and
                        // drops `Cmd::Retire` with zero side effects) or
                        // `send(Ok(()))` already won and `try_recv()` sees it,
                        // in which case we MUST finish archiving.
                        ack_rx.close();
                        match ack_rx.try_recv() {
                            Ok(Ok(())) => true,
                            Ok(Err(refusal)) => {
                                let _ = result_tx.send(Err(refusal));
                                return;
                            }
                            Err(_) => {
                                #[cfg(any(test, feature = "test-support"))]
                                runs.note_archive_ack_closed();
                                let _ = result_tx.send(Err(droppen_provider::ArchiveRefusal::Busy(ARCHIVE_BUSY_ERR.to_string())));
                                return;
                            }
                        }
                    }
                };
                if !accepted {
                    return;
                }
                let outcome = finish_retire_and_archive(&runs, &gate_arc, &id_owned, done_rx).await;
                let _ = result_tx.send(outcome);
            });
            return result_rx
                .await
                .unwrap_or_else(|_| Err(droppen_provider::ArchiveRefusal::Other("archive task aborted".to_string())));
        }

        // Fallback when invoked without a `ProviderRegistry` holding the gate.
        match tokio::time::timeout(ARCHIVE_ACK_TIMEOUT, &mut ack_rx).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(refusal))) => return Err(refusal),
            Ok(Err(_)) => {}
            Err(_) => {
                ack_rx.close();
                match ack_rx.try_recv() {
                    Ok(Ok(())) => {}
                    Ok(Err(refusal)) => return Err(refusal),
                    Err(_) => {
                        #[cfg(any(test, feature = "test-support"))]
                        self.runs.note_archive_ack_closed();
                        return Err(droppen_provider::ArchiveRefusal::Busy(ARCHIVE_BUSY_ERR.to_string()));
                    }
                }
            }
        }
        finish_retire_and_archive(&self.runs, gate, id, done_rx).await
    }
}
