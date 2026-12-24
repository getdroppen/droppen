//! Relay latency measurement: concurrent probing ([`MAX_CONCURRENT_PINGS`] at a
//! time), single-failure tolerance matching the web client, a per-relay 60 s
//! miss window before dropping a previous RTT, stale-origin checks, and
//! reconnect re-measurement after network outages or sleep.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::StreamExt;

use super::{origin_ok, Event, Manager, MEASURE_EVERY};

/// Maximum relays probed concurrently in one measurement batch.
const MAX_CONCURRENT_PINGS: usize = 8;
/// Per-request timeout for `GET /v1/ping` probes (set on [`super::http_client`]).
pub(super) const PING_TIMEOUT: Duration = Duration::from_millis(2500);
/// Continuous miss window before a relay's previous RTT is dropped.
pub(super) const RETRY_AFTER: Duration = Duration::from_secs(60);

/// Why a measurement batch was started (for debug logging and wall-clock tracking).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeasureKind {
    /// A regular measurement round (periodic, directory change, reconnect, or origin re-measure).
    Round,
    /// A follow-up retry of relays whose miss window reached [`RETRY_AFTER`].
    Retry,
}

impl MeasureKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Round => "round",
            Self::Retry => "retry",
        }
    }
}

/// One relay's probe outcome within a measurement batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    /// Relay id from `directory`.
    pub id: String,
    /// Relay origin that was probed (checked against current `directory`).
    pub origin: String,
    /// Measured round-trip time in milliseconds, or `None` if probing failed.
    pub rtt_ms: Option<u32>,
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
    /// at once), skipping any still being timed.
    pub(super) fn measure(&self) {
        let targets: Vec<(String, String)> = self.directory.iter().map(|(i, o)| (i.clone(), o.clone())).collect();
        self.measure_targets(targets, MeasureKind::Round);
    }

    /// Whether reconnecting to the hub (`HubUp`) should immediately trigger a
    /// fresh measurement round: any listed relay lacks an RTT, has an
    /// unresolved miss, or the last completed round is at least
    /// [`MEASURE_EVERY`] old by wall clock (or the wall clock moved backwards).
    pub(super) fn should_measure_on_hub_up(&self) -> bool {
        if self.directory.is_empty() {
            return false;
        }
        if !self.missed_since.is_empty() || self.directory.keys().any(|id| !self.rtts.contains_key(id)) {
            return true;
        }
        let now_wall = self.shared.dual_clock.wall_ms();
        let every_ms = MEASURE_EVERY.as_millis() as u64;
        self.last_measured_wall_ms
            .is_none_or(|last| now_wall.checked_sub(last).is_none_or(|elapsed| elapsed >= every_ms))
    }

    /// Earliest deadline (`first_missed + RETRY_AFTER`) among missed relays not
    /// currently in flight, when connected to the hub and able to probe.
    pub(super) fn retry_at(&self) -> Option<tokio::time::Instant> {
        if self.hub.is_none() || self.http.is_none() || self.missed_since.is_empty() {
            return None;
        }
        let in_flight = self.measuring.0.lock().unwrap_or_else(|e| e.into_inner());
        self.missed_since
            .iter()
            .filter(|(id, _)| !in_flight.contains(*id))
            .map(|(_, since)| *since + RETRY_AFTER)
            .min()
    }

    /// Probe relays whose continuous miss window has reached [`RETRY_AFTER`].
    pub(super) fn measure_retry(&self) {
        if self.hub.is_none() {
            return;
        }
        let now = tokio::time::Instant::now();
        let targets: Vec<(String, String)> = self
            .missed_since
            .iter()
            .filter(|(_, since)| now.saturating_duration_since(**since) >= RETRY_AFTER)
            .filter_map(|(id, _)| self.directory.get(id).map(|origin| (id.clone(), origin.clone())))
            .collect();
        self.measure_targets(targets, MeasureKind::Retry);
    }

    fn measure_targets(&self, targets: Vec<(String, String)>, kind: MeasureKind) {
        let Some(http) = self.http.clone() else { return };
        let (targets, in_flight) = self.measuring.begin(targets);
        if targets.is_empty() {
            return;
        }
        let events = self.events.clone();
        let insecure = self.insecure;
        tokio::spawn(async move {
            let started = Instant::now();
            let results: Vec<Probe> = futures_util::stream::iter(targets)
                .map(|(id, origin)| {
                    let http = http.clone();
                    async move {
                        let rtt_ms = ping(&http, &origin, insecure).await;
                        Probe { id, origin, rtt_ms }
                    }
                })
                .buffer_unordered(MAX_CONCURRENT_PINGS)
                .collect()
                .await;
            let elapsed = started.elapsed();
            drop(in_flight);
            let _ = events.send(Event::Measured { results, kind, elapsed });
        });
    }

    /// Apply a completed measurement batch: discard results whose relay left
    /// the directory or changed origin (re-measuring the new origin), ignore
    /// misses while disconnected from the hub, drop a relay's RTT once it has
    /// been missed for at least [`RETRY_AFTER`], log a `DEBUG` summary when
    /// any relay missed, and report changes.
    pub(super) fn on_measured(&mut self, results: Vec<Probe>, kind: MeasureKind, elapsed: Duration) {
        let now = tokio::time::Instant::now();
        let connected = self.hub.is_some();
        let tried = results.len();
        let mut missed = 0usize;
        let mut remeasure = Vec::new();

        for Probe { id, origin, rtt_ms } in results {
            let Some(current_origin) = self.directory.get(&id) else {
                continue;
            };
            if current_origin != &origin {
                remeasure.push((id, current_origin.clone()));
                continue;
            }
            match rtt_ms {
                Some(ms) => {
                    self.rtts.insert(id.clone(), ms);
                    self.missed_since.remove(&id);
                }
                None => {
                    missed += 1;
                    if connected {
                        let first = *self.missed_since.entry(id.clone()).or_insert(now);
                        if now.saturating_duration_since(first) >= RETRY_AFTER {
                            self.rtts.remove(&id);
                            self.missed_since.remove(&id);
                        }
                    }
                }
            }
        }

        if connected && kind == MeasureKind::Round {
            self.last_measured_wall_ms = Some(self.shared.dual_clock.wall_ms());
        }

        if missed > 0 {
            tracing::debug!(
                kind = kind.as_str(),
                tried,
                missed,
                elapsed_ms = elapsed.as_millis() as u64,
                "some relays did not answer the ping batch"
            );
        }

        self.report();

        if !remeasure.is_empty() {
            self.measure_targets(remeasure, MeasureKind::Round);
        }
    }
}

/// The round trip to a relay: four `GET /v1/ping` requests (each capped at
/// [`PING_TIMEOUT`] via [`super::http_client`], tolerating at most one
/// failure), dropping the first successful sample (DNS, TLS) and taking
/// [`median_after_first`] of the rest.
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
        let ok = http.get(&url).send().await.is_ok_and(|r| r.status().is_success());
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
