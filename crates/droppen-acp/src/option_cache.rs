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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn sample_option(id: &str) -> ConfigOption {
        serde_json::from_value(json!({
            "id": id,
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": "m1",
            "options": [{ "value": "m1", "name": "Model 1" }]
        }))
        .expect("config option")
    }

    #[test]
    fn remember_ignores_empty_and_forget_clears() {
        let cache = OptionCache::new();
        cache.remember("k", &[], &[], None);
        assert!(cache.get("k").is_none());

        let opt = sample_option("model");
        cache.remember("k", std::slice::from_ref(&opt), &["m1".into()], None);
        let got = cache.get("k").expect("cached");
        assert_eq!(got.options.len(), 1);
        assert_eq!(got.available_models, vec!["m1"]);
        assert!(got.found_nothing.is_none());

        cache.forget("k");
        assert!(cache.get("k").is_none());
    }

    #[tokio::test]
    async fn empty_probe_expires_after_ttl_and_errors_are_not_cached() {
        // Long TTL proves errors are not cached and empty probes stay cached within TTL without racing the wall clock.
        let cache = OptionCache::with_empty_ttl(Duration::from_secs(60));
        let calls = AtomicUsize::new(0);

        let err: Result<Offered, &str> = cache
            .get_or_probe("err", || async {
                calls.fetch_add(1, Ordering::SeqCst);
                Err("boom")
            })
            .await;
        assert!(matches!(err, Err("boom")));
        assert!(cache.get("err").is_none());

        let first: Offered = cache
            .get_or_probe("empty", || async {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok::<_, ()>(Offered::default())
            })
            .await
            .unwrap();
        assert!(first.is_empty());
        assert!(first.found_nothing.is_some());

        // Within TTL, second call hits cache without probing.
        let _ = cache
            .get_or_probe("empty", || async {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok::<_, ()>(Offered::default())
            })
            .await
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(cache.get("empty").is_some());

        // Short TTL proves an empty probe expires after its TTL and triggers a fresh probe.
        let expiring = OptionCache::with_empty_ttl(Duration::from_millis(5));
        let expiring_calls = AtomicUsize::new(0);
        let first_expiring: Offered = expiring
            .get_or_probe("empty", || async {
                expiring_calls.fetch_add(1, Ordering::SeqCst);
                Ok::<_, ()>(Offered::default())
            })
            .await
            .unwrap();
        assert!(first_expiring.is_empty());
        assert!(first_expiring.found_nothing.is_some());

        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(expiring.get("empty").is_none());
        let _ = expiring
            .get_or_probe("empty", || async {
                expiring_calls.fetch_add(1, Ordering::SeqCst);
                Ok::<_, ()>(Offered::default())
            })
            .await
            .unwrap();
        assert_eq!(expiring_calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn single_flight_deduplicates_concurrent_probes() {
        let cache = Arc::new(OptionCache::new());
        let probes = Arc::new(AtomicUsize::new(0));
        let opt = sample_option("model");

        let mut tasks = Vec::new();
        for _ in 0..5 {
            let c = cache.clone();
            let p = probes.clone();
            let o = opt.clone();
            tasks.push(tokio::spawn(async move {
                c.get_or_probe("shared", || async move {
                    p.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(25)).await;
                    Ok::<_, ()>(Offered {
                        options: vec![o],
                        available_models: vec!["m1".into()],
                        modes: None,
                        found_nothing: None,
                    })
                })
                .await
                .unwrap()
            }));
        }
        for t in tasks {
            let offered = t.await.unwrap();
            assert_eq!(offered.options.len(), 1);
        }
        assert_eq!(probes.load(Ordering::SeqCst), 1);
    }
}
