//! Shared PTY login terminal tracker and reaper for interactive CLI sign-in
//! wizards (`claude auth login`, `agy acp --login`).
//!
//! Serializes overlapping start requests per account, replaces any prior
//! abandoned login terminal instead of dead-ending on 409, holds the account's
//! [`ProbeLock`] for the lifetime of the terminal so background quota probes
//! cannot race interactive credential writes, and reaps dangling terminals
//! after [`LOGIN_TERMINAL_TIMEOUT`].

use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::task::AbortHandle;
use tokio::time::Instant;

use droppen_workbench::terminals::{CreateSpec, Registry};

use crate::quota::readings::ProbeLock;

/// How long an interactive login start waits for an in-flight probe to finish
/// before reporting busy.
pub const LOGIN_LOCK_WAIT: Duration = Duration::from_secs(10);

/// Maximum lifetime of a dangling interactive login terminal before the server
/// reaps it and releases its [`ProbeLock`].
pub const LOGIN_TERMINAL_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// Poll interval while waiting briefly for an interactive probe lock.
const LOCK_POLL_EVERY: Duration = Duration::from_millis(50);

/// Try to acquire [`ProbeLock`] at `path`, polling briefly up to `wait` so an
/// interactive login or verify call waits out an in-flight background probe.
pub async fn acquire_probe_lock_within(path: &Path, wait: Duration) -> io::Result<Option<ProbeLock>> {
    let deadline = Instant::now() + wait;
    loop {
        if let Some(lock) = ProbeLock::try_acquire(path)? {
            return Ok(Some(lock));
        }
        let now = Instant::now();
        if now >= deadline {
            return Ok(None);
        }
        tokio::time::sleep(LOCK_POLL_EVERY.min(deadline - now)).await;
    }
}

/// Failure while spawning a tracked, probe-locked interactive login terminal.
#[derive(Debug)]
pub enum SpawnLoginError {
    /// A background usage/model probe still holds the account's [`ProbeLock`].
    Busy,
    /// Could not open or lock the probe lock file.
    LockIo(io::Error),
    /// Could not open the PTY or spawn the login command.
    Terminal(String),
}

struct ActiveLogin {
    generation: u64,
    terminal_id: String,
    timeout: AbortHandle,
}

/// Tracks each account's active interactive login terminal across providers so
/// reopening a login dialog cleanly replaces any abandoned terminal and
/// dangling terminals are reaped after `login_timeout`.
pub struct UsageLogins {
    login_timeout: Duration,
    next_gen: AtomicU64,
    active: Mutex<HashMap<String, ActiveLogin>>,
    starting: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl Default for UsageLogins {
    fn default() -> Self {
        Self {
            login_timeout: LOGIN_TERMINAL_TIMEOUT,
            next_gen: AtomicU64::new(0),
            active: Mutex::new(HashMap::new()),
            starting: Mutex::new(HashMap::new()),
        }
    }
}

impl UsageLogins {
    /// Empty tracker for one server instance with [`LOGIN_TERMINAL_TIMEOUT`].
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Empty tracker with an explicit dangling-login timeout (for tests).
    pub fn with_timeout(login_timeout: Duration) -> Arc<Self> {
        Arc::new(Self {
            login_timeout,
            next_gen: AtomicU64::new(0),
            active: Mutex::new(HashMap::new()),
            starting: Mutex::new(HashMap::new()),
        })
    }

    /// Configured timeout after which dangling login terminals are reaped.
    pub fn login_timeout(&self) -> Duration {
        self.login_timeout
    }

    fn next_generation(&self) -> u64 {
        self.next_gen.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn start_mutex(&self, account_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.starting
            .lock()
            .expect("usage logins starting map poisoned")
            .entry(account_id.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    fn take_active(&self, account_id: &str) -> Option<String> {
        let prev = self.active.lock().expect("usage logins map poisoned").remove(account_id)?;
        prev.timeout.abort();
        Some(prev.terminal_id)
    }

    fn record(&self, account_id: String, generation: u64, terminal_id: String, timeout: AbortHandle, exited: &AtomicBool) {
        let mut active = self.active.lock().expect("usage logins map poisoned");
        if exited.load(Ordering::SeqCst) {
            timeout.abort();
            return;
        }
        if let Some(prev) = active.insert(
            account_id,
            ActiveLogin {
                generation,
                terminal_id,
                timeout,
            },
        ) {
            prev.timeout.abort();
        }
    }

    fn clear_if_generation(&self, account_id: &str, generation: u64) {
        let mut active = self.active.lock().expect("usage logins map poisoned");
        if active.get(account_id).is_some_and(|entry| entry.generation == generation) {
            if let Some(removed) = active.remove(account_id) {
                removed.timeout.abort();
            }
        }
    }

    /// Whether this server currently tracks a live login terminal for `account_id`.
    pub fn has_active(&self, account_id: &str) -> bool {
        self.active.lock().expect("usage logins map poisoned").contains_key(account_id)
    }

    /// Spawn an interactive login terminal for `account_id` while holding the
    /// account's [`ProbeLock`] at `lock_path`.
    ///
    /// Replaces any prior tracked login terminal for the same account, keeps
    /// the [`ProbeLock`] held until the terminal exits, and schedules a reaper
    /// after `login_timeout`.
    pub async fn spawn_locked(
        self: &Arc<Self>,
        terminals: &Arc<Registry>,
        account_id: &str,
        lock_path: &Path,
        lock_wait: Duration,
        login_timeout: Duration,
        mut spec: CreateSpec,
    ) -> Result<String, SpawnLoginError> {
        let _serial = self.start_mutex(account_id).lock_owned().await;

        if let Some(previous_terminal_id) = self.take_active(account_id) {
            let _ = terminals.kill_terminal(&previous_terminal_id);
        }

        let lock = acquire_probe_lock_within(lock_path, lock_wait)
            .await
            .map_err(SpawnLoginError::LockIo)?
            .ok_or(SpawnLoginError::Busy)?;

        let generation = self.next_generation();
        let exited = Arc::new(AtomicBool::new(false));
        let exited_on_exit = exited.clone();
        let logins_on_exit = self.clone();
        let account_id_on_exit = account_id.to_string();

        spec.on_exit = Some(Box::new(move |_code| {
            exited_on_exit.store(true, Ordering::SeqCst);
            logins_on_exit.clear_if_generation(&account_id_on_exit, generation);
            drop(lock);
        }));

        let info = terminals
            .create_terminal_with(spec)
            .await
            .map_err(|error| SpawnLoginError::Terminal(error.to_string()))?;

        let weak_terminals = Arc::downgrade(terminals);
        let timeout_tid = info.id.clone();
        let timeout_account = account_id.to_string();
        let timeout = tokio::spawn(async move {
            tokio::time::sleep(login_timeout).await;
            if let Some(registry) = weak_terminals.upgrade() {
                if registry.kill_terminal(&timeout_tid) {
                    tracing::info!(
                        account = %timeout_account,
                        terminal = %timeout_tid,
                        "reaped dangling login terminal after timeout"
                    );
                }
            }
        })
        .abort_handle();

        self.record(account_id.to_string(), generation, info.id.clone(), timeout, &exited);
        Ok(info.id)
    }
}

impl Drop for UsageLogins {
    fn drop(&mut self) {
        if let Ok(mut active) = self.active.lock() {
            for (_, entry) in active.drain() {
                entry.timeout.abort();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn usage_logins_tracks_and_replaces_by_generation() {
        let logins = UsageLogins::with_timeout(Duration::from_secs(60));
        let exited = AtomicBool::new(false);
        let g1 = logins.next_generation();
        let h1 = tokio::spawn(std::future::pending::<()>());
        logins.record("acc-1".into(), g1, "term-1".into(), h1.abort_handle(), &exited);
        assert!(logins.has_active("acc-1"));

        // Stale generation clear does not disturb a newer active entry.
        let g2 = logins.next_generation();
        let h2 = tokio::spawn(std::future::pending::<()>());
        logins.record("acc-1".into(), g2, "term-2".into(), h2.abort_handle(), &exited);
        assert!(h1.await.expect_err("cancelled").is_cancelled(), "replacing an active login aborts the prior timeout");
        logins.clear_if_generation("acc-1", g1);
        assert!(logins.has_active("acc-1"));
        assert_eq!(logins.take_active("acc-1").as_deref(), Some("term-2"));
        assert!(!logins.has_active("acc-1"));
        assert!(h2.await.expect_err("cancelled").is_cancelled(), "taking an active login aborts its timeout");
    }
}
