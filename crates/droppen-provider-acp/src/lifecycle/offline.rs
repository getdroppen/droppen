//! Per-session serialization for offline ACP transcript operations
//! (`permission_picked`, `archive_acp`, and `unarchive_acp`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Per-session serializer for offline ACP transcript mutations.
///
/// Lock ordering: always acquire `SpawnGate` (when needed) before any
/// per-session [`OfflineTicket::lock`], and never hold the inner map mutex
/// across `.await`.
#[derive(Default)]
pub(crate) struct OfflinePermissions {
    inner: Arc<Mutex<HashMap<String, SessionOfflineState>>>,
}

struct SessionOfflineState {
    op_lock: Arc<tokio::sync::Mutex<()>>,
    active: usize,
}

/// Reservation for one offline transcript operation on a session.
/// Dropping it decrements the active counter and prunes idle map entries.
pub(crate) struct OfflineTicket {
    inner: Arc<Mutex<HashMap<String, SessionOfflineState>>>,
    id: String,
    op_lock: Arc<tokio::sync::Mutex<()>>,
}

impl OfflinePermissions {
    /// Reserve the per-session lock entry for session `id`.
    pub(crate) fn begin(&self, id: &str) -> OfflineTicket {
        let mut sessions = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let state = sessions.entry(id.to_owned()).or_insert_with(|| SessionOfflineState {
            op_lock: Arc::new(tokio::sync::Mutex::new(())),
            active: 0,
        });
        state.active += 1;
        let op_lock = state.op_lock.clone();
        OfflineTicket {
            inner: self.inner.clone(),
            id: id.to_owned(),
            op_lock,
        }
    }

    #[cfg(test)]
    pub(crate) fn is_idle(&self) -> bool {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }
}

impl OfflineTicket {
    pub(super) fn id(&self) -> &str {
        &self.id
    }

    pub(super) async fn lock(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.op_lock.lock().await
    }
}

impl Drop for OfflineTicket {
    fn drop(&mut self) {
        let mut sessions = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(state) = sessions.get_mut(&self.id) {
            state.active = state.active.saturating_sub(1);
            if state.active == 0 {
                sessions.remove(&self.id);
            }
        }
    }
}

/// Test-only one-shot synchronization gates for offline permission race tests.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct OfflineTestHooks {
    pause_start: Mutex<Option<PauseGate>>,
    pause_open: Mutex<Option<PauseGate>>,
    pause_append: Mutex<Option<PauseGate>>,
    pause_send_before_gate: Mutex<Option<PauseGate>>,
    pause_reopen_before_transcript: Mutex<Option<PauseGate>>,
    archive_wait: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
}

#[cfg(test)]
struct PauseGate {
    entered: tokio::sync::oneshot::Sender<()>,
    release: tokio::sync::oneshot::Receiver<()>,
    done: tokio::sync::oneshot::Sender<()>,
}

#[cfg(test)]
pub(crate) struct PauseControl {
    pub(crate) entered: tokio::sync::oneshot::Receiver<()>,
    pub(crate) release: tokio::sync::oneshot::Sender<()>,
    pub(crate) done: tokio::sync::oneshot::Receiver<()>,
}

#[cfg(test)]
pub(crate) struct DoneOnDrop(Option<tokio::sync::oneshot::Sender<()>>);

#[cfg(test)]
impl Drop for DoneOnDrop {
    fn drop(&mut self) {
        if let Some(tx) = self.0.take() {
            let _ = tx.send(());
        }
    }
}

#[cfg(test)]
impl PauseGate {
    fn pair() -> (Self, PauseControl) {
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        (
            Self {
                entered: entered_tx,
                release: release_rx,
                done: done_tx,
            },
            PauseControl {
                entered: entered_rx,
                release: release_tx,
                done: done_rx,
            },
        )
    }

    async fn wait(self) -> DoneOnDrop {
        let _ = self.entered.send(());
        let _ = self.release.await;
        DoneOnDrop(Some(self.done))
    }
}

#[cfg(test)]
impl OfflineTestHooks {
    pub(crate) fn pause_next_start(&self) -> PauseControl {
        let (gate, control) = PauseGate::pair();
        *self.pause_start.lock().expect("pause_start poisoned") = Some(gate);
        control
    }

    pub(crate) fn pause_next_open(&self) -> PauseControl {
        let (gate, control) = PauseGate::pair();
        *self.pause_open.lock().expect("pause_open poisoned") = Some(gate);
        control
    }

    pub(crate) fn pause_next_append(&self) -> PauseControl {
        let (gate, control) = PauseGate::pair();
        *self.pause_append.lock().expect("pause_append poisoned") = Some(gate);
        control
    }

    pub(crate) fn pause_next_send_before_gate(&self) -> PauseControl {
        let (gate, control) = PauseGate::pair();
        *self.pause_send_before_gate.lock().expect("pause_send_before_gate poisoned") = Some(gate);
        control
    }

    pub(crate) fn pause_next_reopen_before_transcript(&self) -> PauseControl {
        let (gate, control) = PauseGate::pair();
        *self
            .pause_reopen_before_transcript
            .lock()
            .expect("pause_reopen_before_transcript poisoned") = Some(gate);
        control
    }

    pub(crate) fn watch_next_archive_wait(&self) -> tokio::sync::oneshot::Receiver<()> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        *self.archive_wait.lock().expect("archive_wait poisoned") = Some(tx);
        rx
    }

    pub(crate) async fn wait_start(&self) -> Option<DoneOnDrop> {
        let gate = self.pause_start.lock().expect("pause_start poisoned").take();
        match gate {
            Some(gate) => Some(gate.wait().await),
            None => None,
        }
    }

    pub(super) async fn wait_open(&self) -> Option<DoneOnDrop> {
        let gate = self.pause_open.lock().expect("pause_open poisoned").take();
        match gate {
            Some(gate) => Some(gate.wait().await),
            None => None,
        }
    }

    pub(super) async fn wait_append(&self) -> Option<DoneOnDrop> {
        let gate = self.pause_append.lock().expect("pause_append poisoned").take();
        match gate {
            Some(gate) => Some(gate.wait().await),
            None => None,
        }
    }

    pub(super) async fn wait_send_before_gate(&self) -> Option<DoneOnDrop> {
        let gate = self
            .pause_send_before_gate
            .lock()
            .expect("pause_send_before_gate poisoned")
            .take();
        match gate {
            Some(gate) => Some(gate.wait().await),
            None => None,
        }
    }

    pub(super) async fn wait_reopen_before_transcript(&self) -> Option<DoneOnDrop> {
        let gate = self
            .pause_reopen_before_transcript
            .lock()
            .expect("pause_reopen_before_transcript poisoned")
            .take();
        match gate {
            Some(gate) => Some(gate.wait().await),
            None => None,
        }
    }

    pub(super) fn notify_archive_wait(&self) {
        let tx = self.archive_wait.lock().expect("archive_wait poisoned").take();
        if let Some(tx) = tx {
            let _ = tx.send(());
        }
    }
}
