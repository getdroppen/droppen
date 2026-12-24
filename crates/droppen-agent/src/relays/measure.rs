//! Relay latency measurement ([`Measuring`], [`Manager::measure`], [`ping`],
//! [`web_of`]).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use super::{origin_ok, Event, Manager};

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
    /// Time every listed relay (in the background), but none that is
    /// still being timed.
    pub(super) fn measure(&self) {
        let Some(http) = self.http.clone() else { return };
        let targets: Vec<(String, String)> = self.directory.iter().map(|(i, o)| (i.clone(), o.clone())).collect();
        let (targets, in_flight) = self.measuring.begin(targets);
        if targets.is_empty() {
            return;
        }
        let events = self.events.clone();
        let insecure = self.insecure;
        tokio::spawn(async move {
            let mut rtts = BTreeMap::new();
            let mut tried = Vec::new();
            for (id, origin) in targets {
                if let Some(ms) = ping(&http, &origin, insecure).await {
                    rtts.insert(id.clone(), ms);
                }
                tried.push(id);
            }
            drop(in_flight);
            let _ = events.send(Event::Measured(tried, rtts));
        });
    }
}

/// The round trip to a relay: four `GET /v1/ping`, the first dropped, the
/// median of the rest (ms). `http` is [`super::http_client`]'s.
pub(super) async fn ping(http: &reqwest::Client, origin: &str, insecure: bool) -> Option<u32> {
    // Address literals never reach the client's resolver: checked here.
    if !origin_ok(origin, insecure) {
        return None;
    }
    let url = format!("{}/v1/ping", web_of(origin));
    let mut samples = Vec::new();
    for i in 0..4 {
        let t0 = Instant::now();
        let ok = http.get(&url).send().await.is_ok_and(|r| r.status().is_success());
        if !ok {
            return None;
        }
        if i > 0 {
            samples.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
    }
    samples.sort_by(|a, b| a.total_cmp(b));
    Some(samples[samples.len() / 2].round().max(1.0) as u32)
}

/// `wss://x` → `https://x`, `ws://` → `http://`.
pub(super) fn web_of(origin: &str) -> String {
    match origin.split_once("://") {
        Some(("ws", rest)) => format!("http://{rest}"),
        Some((_, rest)) => format!("https://{rest}"),
        None => origin.to_string(),
    }
}
