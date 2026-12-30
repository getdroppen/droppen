//! Test-only helpers for overriding the `agy` executable path without mutating
//! process-global `PATH` or environment variables.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

fn overrides() -> &'static Mutex<HashMap<PathBuf, PathBuf>> {
    static MAP: OnceLock<Mutex<HashMap<PathBuf, PathBuf>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn canonical_key(home: &Path) -> PathBuf {
    home.canonicalize().unwrap_or_else(|_| home.to_path_buf())
}

/// Look up a per-home `agy` binary override registered via [`AgyBinGuard`].
pub(crate) fn agy_bin_override(home: &Path) -> Option<String> {
    let key = canonical_key(home);
    let guard = overrides().lock().unwrap_or_else(|e| e.into_inner());
    guard
        .get(&key)
        .or_else(|| guard.get(home))
        .map(|path| path.to_string_lossy().into_owned())
}

/// Where a test holds every session driver that starts, before it takes its
/// first command, until [`StartHold::release`]
/// ([`crate::AgyRuns::hold_driver_starts`]).
#[cfg(test)]
pub(crate) struct StartHold {
    waiting: std::sync::atomic::AtomicUsize,
    release: tokio::sync::Semaphore,
}

#[cfg(test)]
impl StartHold {
    pub(crate) fn new() -> Self {
        Self {
            waiting: std::sync::atomic::AtomicUsize::new(0),
            release: tokio::sync::Semaphore::new(0),
        }
    }

    /// Hold a driver here until it is let go.
    pub(crate) async fn hold(&self) {
        use std::sync::atomic::Ordering;
        self.waiting.fetch_add(1, Ordering::SeqCst);
        if let Ok(permit) = self.release.acquire().await {
            permit.forget();
        }
        self.waiting.fetch_sub(1, Ordering::SeqCst);
    }

    /// How many drivers are held here.
    pub(crate) fn waiting(&self) -> usize {
        self.waiting.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Let one held driver go on.
    pub(crate) fn release(&self) {
        self.release.add_permits(1);
    }
}

/// Test-only one-shot synchronization gates for cold-open / archive race tests.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct ColdOpenTestHooks {
    pause_send_before_gate: Mutex<Option<TestPauseGate>>,
    pause_cold_open_before_transcript: Mutex<Option<TestPauseGate>>,
}

#[cfg(test)]
struct TestPauseGate {
    entered: tokio::sync::oneshot::Sender<()>,
    release: tokio::sync::oneshot::Receiver<()>,
}

#[cfg(test)]
pub(crate) struct TestPauseControl {
    pub(crate) entered: tokio::sync::oneshot::Receiver<()>,
    pub(crate) release: tokio::sync::oneshot::Sender<()>,
}

#[cfg(test)]
impl TestPauseGate {
    fn pair() -> (Self, TestPauseControl) {
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        (
            Self {
                entered: entered_tx,
                release: release_rx,
            },
            TestPauseControl {
                entered: entered_rx,
                release: release_tx,
            },
        )
    }

    async fn wait(self) {
        let _ = self.entered.send(());
        let _ = self.release.await;
    }
}

#[cfg(test)]
impl ColdOpenTestHooks {
    pub(crate) fn pause_next_send_before_gate(&self) -> TestPauseControl {
        let (gate, control) = TestPauseGate::pair();
        *self.pause_send_before_gate.lock().expect("pause_send_before_gate poisoned") = Some(gate);
        control
    }

    pub(crate) fn pause_next_cold_open_before_transcript(&self) -> TestPauseControl {
        let (gate, control) = TestPauseGate::pair();
        *self
            .pause_cold_open_before_transcript
            .lock()
            .expect("pause_cold_open_before_transcript poisoned") = Some(gate);
        control
    }

    pub(crate) async fn wait_send_before_gate(&self) {
        let pause = self
            .pause_send_before_gate
            .lock()
            .expect("pause_send_before_gate poisoned")
            .take();
        if let Some(pause) = pause {
            pause.wait().await;
        }
    }

    pub(crate) async fn wait_cold_open_before_transcript(&self) {
        let pause = self
            .pause_cold_open_before_transcript
            .lock()
            .expect("pause_cold_open_before_transcript poisoned")
            .take();
        if let Some(pause) = pause {
            pause.wait().await;
        }
    }
}

/// Synchronization control returned by [`pause_next_unarchive_after_hard_link`].
pub struct HardLinkMovePause {
    /// Fires once the blocking move thread has created the destination hard link
    /// and paused right before unlinking the archived source path.
    pub entered: tokio::sync::oneshot::Receiver<()>,
    /// Unblocks the paused blocking thread so it finishes unlinking the source path.
    pub release: std::sync::mpsc::Sender<()>,
}

pub(crate) struct HardLinkMoveGate {
    entered: tokio::sync::oneshot::Sender<()>,
    release: std::sync::mpsc::Receiver<()>,
}

impl HardLinkMoveGate {
    pub(crate) fn pair() -> (Self, HardLinkMovePause) {
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        (
            Self {
                entered: entered_tx,
                release: release_rx,
            },
            HardLinkMovePause {
                entered: entered_rx,
                release: release_tx,
            },
        )
    }

    /// Execute the fallback `hard_link` + source-unlink move on a blocking
    /// thread, pausing deterministically between creating `to` and unlinking
    /// `from` so tests can abort the outer request future while the OS thread
    /// is still in flight.
    pub(crate) async fn run(self, from: &Path, to: &Path) -> std::io::Result<()> {
        let from = from.to_path_buf();
        let to = to.to_path_buf();
        tokio::task::spawn_blocking(move || {
            std::fs::hard_link(&from, &to)?;
            let _ = self.entered.send(());
            let _ = self.release.recv();
            match std::fs::remove_file(&from) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error),
            }
        })
        .await
        .map_err(|error| std::io::Error::other(format!("rename task failed: {error}")))?
    }
}

impl crate::AgyRuns {
    pub(crate) fn arm_unarchive_move_pause(&self) -> HardLinkMovePause {
        let (gate, pause) = HardLinkMoveGate::pair();
        *self.unarchive_move_pause.lock().expect("unarchive_move_pause poisoned") = Some(gate);
        pause
    }

    pub(crate) async fn unarchive_file_or_paused(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        let gate = self
            .unarchive_move_pause
            .lock()
            .expect("unarchive_move_pause poisoned")
            .take();
        match gate {
            Some(gate) => gate.run(from, to).await,
            None => droppen_acp::store::unarchive_file(from, to).await,
        }
    }
}

/// Arm a one-shot blocking pause between `hard_link` and source `remove_file`
/// for the next Antigravity unarchive on `provider`.
pub fn pause_next_unarchive_after_hard_link(provider: &crate::Agy) -> HardLinkMovePause {
    provider.runs.arm_unarchive_move_pause()
}

/// RAII guard registering a fake `agy` executable for a single test `home`
/// directory so parallel integration tests never race on `PATH` or global env.
pub struct AgyBinGuard {
    key: PathBuf,
    previous: Option<PathBuf>,
}

impl AgyBinGuard {
    /// Point `launch_agy` calls whose `paths.home` matches `home` at `bin`.
    pub fn for_home(home: &Path, bin: &Path) -> Self {
        let key = canonical_key(home);
        let previous = overrides()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.clone(), bin.to_path_buf());
        Self { key, previous }
    }
}

impl Drop for AgyBinGuard {
    fn drop(&mut self) {
        let mut map = overrides().lock().unwrap_or_else(|e| e.into_inner());
        match self.previous.take() {
            Some(prev) => {
                map.insert(self.key.clone(), prev);
            }
            None => {
                map.remove(&self.key);
            }
        }
    }
}
