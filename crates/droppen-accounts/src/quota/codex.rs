//! In-memory cache for Codex's local rolling-window quota.
//!
//! Kept strictly in memory (never written to `<data>/accounts/<id>/usage.json`)
//! so external account pickers scanning `accounts/*/usage.json` never mistake a
//! Codex reading for a Claude account.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use futures_util::future::FutureExt;

use super::{CodexQuota, Pending, ProbeRoots, USAGE_TTL};
use crate::login::Login;

/// One reading, successful or not.
#[derive(Debug, Clone)]
struct CacheEntry {
    /// When the last attempt finished: this is what [`USAGE_TTL`] governs, so
    /// an app server that hangs costs one probe per TTL, not one per request.
    at: Instant,
    /// The last reading actually produced, kept across a later failure. It
    /// carries its own `updatedAt`, so keeping it is honest: the panel shows
    /// the number it was given and the age it was given at.
    quota: Option<CodexQuota>,
}

/// The Codex reading, cached for the process.
///
/// One entry, because Codex has one config root on this machine — unlike the
/// Claude cache next door, which is keyed per login. Concurrent callers
/// collapse onto the one probe in flight.
pub struct CodexQuotaCache {
    probe: ProbeRoots,
    /// Codex's login, which reads the reading.
    login: Arc<dyn Login>,
    entry: Mutex<Option<CacheEntry>>,
    pub(super) in_flight: Mutex<Option<Pending>>,
}

impl CodexQuotaCache {
    /// An empty cache for one server instance, filled by `login`'s reading
    /// of its own login ([`Login::local_quota`]).
    pub fn new(probe: ProbeRoots, login: Arc<dyn Login>) -> Self {
        Self {
            probe,
            login,
            entry: Mutex::new(None),
            in_flight: Mutex::new(None),
        }
    }

    /// What the cache holds right now; never spawns anything, never waits.
    pub fn cached(&self) -> Option<CodexQuota> {
        self.entry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .and_then(|entry| entry.quota.clone())
    }

    /// Start a probe when the reading has aged out, and hand back the run in
    /// flight so a caller can wait for it — or not.
    pub fn refresh(self: &Arc<Self>) -> Option<Pending> {
        if let Some(entry) = self
            .entry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
        {
            if entry.at.elapsed() < USAGE_TTL {
                return None;
            }
        }
        let mut in_flight = self
            .in_flight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(running) = in_flight.as_ref() {
            return Some(running.clone());
        }

        let cache = self.clone();
        let pending: Pending = async move {
            let quota = match cache.login.local_quota(&cache.probe) {
                Some(read) => read.await,
                None => None,
            };
            cache.store(quota);
            *cache
                .in_flight
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        }
        .boxed()
        .shared();

        // Driven even if nobody awaits it: a caller that gave up on the collect
        // budget still wants the reading ready for the next poll.
        tokio::spawn(pending.clone());
        *in_flight = Some(pending.clone());
        Some(pending)
    }

    /// Record a reading, keeping the last one behind a failure.
    pub(super) fn store(&self, quota: Option<CodexQuota>) {
        let mut entry = self.entry.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let kept = quota.or_else(|| entry.as_ref().and_then(|previous| previous.quota.clone()));
        *entry = Some(CacheEntry {
            at: Instant::now(),
            quota: kept,
        });
    }
}
