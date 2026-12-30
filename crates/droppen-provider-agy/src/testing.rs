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
