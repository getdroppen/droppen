//! Relay latency measurement: concurrent probing (`MAX_CONCURRENT_PINGS` at a
//! time), single-failure tolerance matching the web client, one-shot 60 s retry
//! of missed relays before dropping their previous RTT, and stale-origin checks.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::StreamExt;

use super::{origin_ok, Event, Manager};

/// Maximum relays probed concurrently in one measurement round.
const MAX_CONCURRENT_PINGS: usize = 8;
/// Per-request timeout for `GET /v1/ping` probes (does not alter the shared
/// HTTP client's default timeout for any other use).
pub(super) const PING_TIMEOUT: Duration = Duration::from_millis(2500);
/// Delay before retrying relays that missed a primary measurement round.
pub(super) const RETRY_AFTER: Duration = Duration::from_secs(60);

/// Missed relays scheduled for one follow-up probe after [`RETRY_AFTER`].
pub(super) struct PendingRetry {
    round: u64,
    at: tokio::time::Instant,
    targets: BTreeMap<String, String>,
}

/// The relays being measured, so a relay is measured once at a time.
#[derive(Clone, Default)]
pub(super) struct Measuring(Arc<Mutex<BTreeSet<String>>>);

/// Relays being measured, until this is dropped.
pub(super) struct InFlight {
    ids: Vec<String>,
    measuring: Measuring,
}

impl Measuring {
    /// Of `targets`, those not being measured already, now marked as being.
    pub(super) fn begin(&self, targets: Vec<(String, String)>) -> (Vec<(String, String)>, InFlight) {
        let mut set = self.0.lock().expect("measuring");
        let targets: Vec<(String, String)> = targets.into_iter().filter(|(id, _)| set.insert(id.clone())).collect();
        let ids = targets.iter().map(|(id, _)| id.clone()).collect();
        (
            targets,
            InFlight {
                ids,
                measuring: self.clone(),
            },
        )
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        let mut set = self.measuring.0.lock().unwrap_or_else(|e| e.into_inner());
        for id in &self.ids {
            set.remove(id);
        }
    }
}

impl Manager {
    /// Time every listed relay (in the background, up to [`MAX_CONCURRENT_PINGS`]
    /// at once), skipping any still being timed. Any pending retry from an
    /// earlier round is cancelled.
    pub(super) fn measure(&mut self) {
        self.pending_retry = None;
        self.measure_round = self.measure_round.wrapping_add(1);
        let targets: Vec<(String, String)> = self.directory.iter().map(|(i, o)| (i.clone(), o.clone())).collect();
        self.measure_targets(targets, false);
    }

    /// When the pending retry is due, if one is scheduled.
    pub(super) fn retry_at(&self) -> Option<tokio::time::Instant> {
        self.pending_retry.as_ref().map(|pending| pending.at)
    }

    /// Drop any pending retry entries whose relay left the directory or changed
    /// origin.
    pub(super) fn prune_pending_retry(&mut self) {
        if let Some(pending) = &mut self.pending_retry {
            pending.targets.retain(|id, origin| self.directory.get(id) == Some(origin));
            if pending.targets.is_empty() {
                self.pending_retry = None;
            }
        }
    }

    /// Run the scheduled one-shot retry for relays that missed the primary round.
    pub(super) fn measure_retry(&mut self) {
        let Some(pending) = self.pending_retry.take() else { return };
        if pending.round != self.measure_round {
            return;
        }
        let targets: Vec<(String, String)> = pending
            .targets
            .into_iter()
            .filter(|(id, origin)| self.directory.get(id) == Some(origin))
            .collect();
        if targets.is_empty() {
            return;
        }
        self.measure_targets(targets, true);
    }

    fn measure_targets(&self, targets: Vec<(String, String)>, is_retry: bool) {
        let Some(http) = self.http.clone() else { return };
        let (targets, in_flight) = self.measuring.begin(targets);
        if targets.is_empty() {
            return;
        }
        let events = self.events.clone();
        let insecure = self.insecure;
        let round = self.measure_round;
        tokio::spawn(async move {
            let started = Instant::now();
            let results: Vec<(String, String, Option<u32>)> = futures_util::stream::iter(targets)
                .map(|(id, origin)| {
                    let http = http.clone();
                    async move {
                        let ms = ping(&http, &origin, insecure).await;
                        (id, origin, ms)
                    }
                })
                .buffer_unordered(MAX_CONCURRENT_PINGS)
                .collect()
                .await;
            let elapsed = started.elapsed();
            drop(in_flight);
            let _ = events.send(Event::Measured {
                results,
                is_retry,
                round,
                elapsed,
            });
        });
    }

    fn schedule_retry(&mut self, targets: BTreeMap<String, String>) {
        match &mut self.pending_retry {
            Some(pending) => {
                pending.round = self.measure_round;
                pending.targets.extend(targets);
            }
            None => {
                self.pending_retry = Some(PendingRetry {
                    round: self.measure_round,
                    at: tokio::time::Instant::now() + RETRY_AFTER,
                    targets,
                });
            }
        }
    }

    /// Apply a completed measurement round: discard results whose relay left
    /// the directory or changed origin (re-measuring the new origin), keep
    /// previous RTTs across a first miss until a single 60 s retry also fails,
    /// log a summary at `DEBUG` when any relay missed, and report changes.
    pub(super) fn on_measured(&mut self, results: Vec<(String, String, Option<u32>)>, is_retry: bool, round: u64, elapsed: Duration) {
        if is_retry && round != self.measure_round {
            let remeasure: Vec<(String, String)> = results
                .into_iter()
                .filter_map(|(id, _, _)| self.directory.get(&id).map(|origin| (id, origin.clone())))
                .collect();
            if !remeasure.is_empty() {
                self.measure_targets(remeasure, false);
            }
            return;
        }

        let tried = results.len();
        let mut missed = 0usize;
        let mut retry_targets = BTreeMap::new();
        let mut remeasure = Vec::new();

        for (id, origin, rtt) in results {
            let Some(current_origin) = self.directory.get(&id) else {
                continue;
            };
            if current_origin != &origin {
                remeasure.push((id, current_origin.clone()));
                continue;
            }
            match rtt {
                Some(ms) => {
                    self.rtts.insert(id.clone(), ms);
                    if let Some(pending) = &mut self.pending_retry {
                        pending.targets.remove(&id);
                        if pending.targets.is_empty() {
                            self.pending_retry = None;
                        }
                    }
                }
                None => {
                    missed += 1;
                    if is_retry {
                        self.rtts.remove(&id);
                    } else {
                        retry_targets.insert(id, origin);
                    }
                }
            }
        }

        self.rtts.retain(|id, _| self.directory.contains_key(id));

        let retry_scheduled = if !is_retry && !retry_targets.is_empty() {
            self.schedule_retry(retry_targets);
            true
        } else {
            false
        };

        if missed > 0 {
            tracing::debug!(
                tried,
                missed,
                elapsed_ms = elapsed.as_millis() as u64,
                retry = retry_scheduled,
                "some relays did not answer the ping round"
            );
        }

        self.report();

        if !remeasure.is_empty() {
            self.measure_targets(remeasure, false);
        }
    }
}

/// The round trip to a relay: four `GET /v1/ping` requests (each capped at
/// [`PING_TIMEOUT`], tolerating at most one failure), dropping the first
/// successful sample (DNS, TLS) and taking [`median_after_first`] of the rest.
/// `http` is [`super::http_client`]'s.
pub(super) async fn ping(http: &reqwest::Client, origin: &str, insecure: bool) -> Option<u32> {
    // Address literals never reach the client's resolver: checked here.
    if !origin_ok(origin, insecure) {
        return None;
    }
    let url = format!("{}/v1/ping", web_of(origin));
    let mut samples = Vec::with_capacity(4);
    let mut failures = 0u8;
    for _ in 0..4 {
        let t0 = Instant::now();
        let ok = http.get(&url).timeout(PING_TIMEOUT).send().await.is_ok_and(|r| r.status().is_success());
        if ok {
            samples.push(t0.elapsed().as_secs_f64() * 1000.0);
        } else {
            failures += 1;
            if failures > 1 {
                return None;
            }
        }
    }
    if samples.len() < 3 {
        return None;
    }
    median_after_first(&samples)
}

/// Median of `samples[1..]` (the first successful probe warms DNS and TLS):
/// the middle value for an odd count, or the mean of the middle two for an
/// even count, rounded to at least 1 ms.
pub(super) fn median_after_first(samples: &[f64]) -> Option<u32> {
    if samples.len() < 2 {
        return None;
    }
    let mut rest = samples[1..].to_vec();
    rest.sort_by(|a, b| a.total_cmp(b));
    let mid = rest.len() / 2;
    let median = if rest.len() % 2 == 1 {
        rest[mid]
    } else {
        (rest[mid - 1] + rest[mid]) / 2.0
    };
    Some(median.round().max(1.0) as u32)
}

/// `wss://x` → `https://x`, `ws://` → `http://`.
pub(super) fn web_of(origin: &str) -> String {
    match origin.split_once("://") {
        Some(("ws", rest)) => format!("http://{rest}"),
        Some((_, rest)) => format!("https://{rest}"),
        None => origin.to_string(),
    }
}
