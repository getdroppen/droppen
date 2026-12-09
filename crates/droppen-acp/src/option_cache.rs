//! Per-key ACP option probe cache with single-flight gating and negative-cache TTL.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::protocol::{ConfigOption, SessionModes};

/// How long an empty option probe result is remembered before retrying.
pub const EMPTY_OFFER_TTL: Duration = Duration::from_secs(60);

/// What an ACP agent or login offers: its configuration options, model effort
/// variants, and legacy session modes.
#[derive(Clone, Default)]
pub struct Offered {
    /// Configuration options (`model`, `thought_level`, `mode`, ...).
    pub options: Vec<ConfigOption>,
    /// Model ids from `models.availableModels` (per-model effort ladders).
    pub available_models: Vec<String>,
    /// Legacy top-level `modes` block, if published.
    pub modes: Option<SessionModes>,
    /// Timestamp recorded when a probe returned neither options nor modes.
    pub found_nothing: Option<Instant>,
}

impl Offered {
    /// Whether neither configuration options nor legacy modes were reported.
    pub fn is_empty(&self) -> bool {
        self.options.is_empty() && self.modes.is_none()
    }
}

/// Thread-safe option cache keyed by agent id or account key, with per-key
/// single-flight probe locks so concurrent requests share one probe.
pub struct OptionCache {
    empty_ttl: Duration,
    entries: Mutex<HashMap<String, Offered>>,
    gates: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl Default for OptionCache {
    fn default() -> Self {
        Self::new()
    }
}

impl OptionCache {
    /// Create an empty cache using [`EMPTY_OFFER_TTL`].
    pub fn new() -> Self {
        Self::with_empty_ttl(EMPTY_OFFER_TTL)
    }

    /// Create an empty cache with a custom TTL for empty probe results.
    pub fn with_empty_ttl(empty_ttl: Duration) -> Self {
        Self {
            empty_ttl,
            entries: Mutex::new(HashMap::new()),
            gates: Mutex::new(HashMap::new()),
        }
    }

    /// Return a live cached entry for `key`, expiring empty probes after `empty_ttl`.
    pub fn get(&self, key: &str) -> Option<Offered> {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .filter(|offered| offered.found_nothing.is_none_or(|at| at.elapsed() < self.empty_ttl))
            .cloned()
    }

    /// Remember non-empty options observed on a fresh session for `key`.
    pub fn remember(
        &self,
        key: &str,
        options: &[ConfigOption],
        available_models: &[String],
        modes: Option<&SessionModes>,
    ) {
        if !options.is_empty() || modes.is_some() {
            self.entries.lock().unwrap_or_else(|e| e.into_inner()).insert(
                key.to_string(),
                Offered {
                    options: options.to_vec(),
                    available_models: available_models.to_vec(),
                    modes: modes.cloned(),
                    found_nothing: None,
                },
            );
        }
    }

    /// Remove any cached entry for `key`.
    pub fn forget(&self, key: &str) {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).remove(key);
    }

    /// Return the cached entry for `key`, or run `probe` under a per-key lock
    /// and store its result (applying [`EMPTY_OFFER_TTL`] when empty).
    pub async fn get_or_probe<E, F, Fut>(&self, key: &str, probe: F) -> Result<Offered, E>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<Offered, E>>,
    {
        if let Some(offered) = self.get(key) {
            return Ok(offered);
        }
        let gate = self
            .gates
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(key.to_string())
            .or_default()
            .clone();
        let _guard = gate.lock().await;
        if let Some(offered) = self.get(key) {
            return Ok(offered);
        }
        let mut offered = probe().await?;
        if offered.is_empty() {
            offered.found_nothing = Some(Instant::now());
        }
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.to_string(), offered.clone());
        Ok(offered)
    }
}
