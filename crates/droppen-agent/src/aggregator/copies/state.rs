//! The copies task across connections: when it may run, signing in, what
//! the hub refused, the store and its purges, and the backoff between.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use droppen_base::backoff::Backoff;
use droppen_client::follow::Floor;
use droppen_client::http::HttpError;
use droppen_client::link::{ConnectError, Link};
use droppen_client::HubUrl;
use droppen_proto::clock_skew::{format_skew_hint, ClockSkewBackoff};
use droppen_proto::record::StreamId;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use super::live::Live;
use super::{
    followed, signers, Env, Fold, Host, KeyRing, PageSource, Status, FLUSH_EVERY, IDLE_EVERY, REFUSED_EVERY, REMOVED_EVERY, RENEW_BEFORE_MS,
    STABLE_AFTER,
};
use crate::aggregator::access::Want;
use crate::aggregator::live::{Key, Published, Slot};
use crate::aggregator::store::CopyStore;
use crate::aggregator::View;

#[cfg(doc)]
use super::MAX_SESSION_BYTES;

/// A stream being followed.
pub(super) struct Sub {
    pub(super) want: Want,
    pub(super) stop: CancellationToken,
}

/// What is stored of a row (no content).
#[derive(Clone)]
pub(super) struct Stored {
    pub(super) stream: StreamId,
    pub(super) epoch: u32,
    pub(super) at_ms: Option<u64>,
    pub(super) too_large: bool,
    /// The last released head's place: the stream read again never goes below it.
    pub(super) floor: Option<Floor>,
}

/// Why a connection ended.
pub(super) enum Ended {
    /// Reconnect (after the backoff).
    Again(String),
    /// The hub refused session renewal due to clock skew.
    ClockSkew { local_ms: u64, server_time_ms: Option<u64> },
    /// The session was refused: mint a new one, then reconnect.
    Unauthorized,
    /// The enrollment, the hub or the keys changed under it: start over now.
    Rebind,
    /// Writing was refused (off, stopped, deleted): drop everything.
    Off,
    /// The link's token.
    Cancelled,
}

/// How the copies task sleeps between rounds.
pub(super) enum CopiesWait {
    Normal(Duration),
    ClockSkew { local_ms: u64, server_time_ms: Option<u64> },
}

/// The copies task's state across connections.
pub(super) struct Copies {
    pub(super) env: Env,
    pub(super) store: Option<CopyStore>,
    pub(super) backoff: Backoff,
    /// No connection before this (ms): `device_removed`, `host_devices_off`,
    /// `rotation_pending`.
    pub(super) quiet_until: Option<u64>,
    /// Parked (R6 review): `rotation_pending` at this chain version — the
    /// quiet ends as soon as the chain moves ([`Copies::unpark_if_moved`]).
    pub(super) parked: Option<u64>,
    /// The device session and when (ms) it expires.
    pub(super) session: Option<(Arc<RwLock<Zeroizing<String>>>, u64)>,
    /// Streams that failed: when they may be read again (ms), and how often they failed.
    pub(super) failures: HashMap<StreamId, (u64, u32)>,
    /// Sessions over [`MAX_SESSION_BYTES`]: not followed again this run.
    pub(super) too_large: HashSet<StreamId>,
    pub(super) http: Option<reqwest::Client>,
    /// The sessions pages opened through the gateway changed.
    pub(super) interest: watch::Receiver<u64>,
}

impl Copies {
    pub(super) fn set_status(&self, f: impl FnOnce(&mut Status)) {
        f(&mut self.env.status.lock().expect("copies status"));
    }

    /// Drop the store and everything held of it; report nothing; the
    /// gateway shows nothing of the others any more.
    pub(super) fn drop_all(&mut self) {
        self.store = None;
        self.session = None;
        self.failures.clear();
        self.too_large.clear();
        self.set_status(|s| *s = Status::default());
        self.env.live.clear();
    }

    /// What the store holds, into memory for the gateway (the hub may be
    /// down: the last copies, as current as they are). Once per open.
    pub(super) fn preload(&self) {
        let Some(store) = self.store.as_ref() else { return };
        let rows = match store.rows() {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(%error, "cannot read the other devices' copies back");
                return;
            }
        };
        let mut held = 0usize;
        for row in rows {
            let key = Key::new(&row.host, row.kind, &row.name);
            if row.too_large {
                self.env.live.too_large(&key);
                continue;
            }
            let (Some(state), Some(head)) = (row.state.as_deref(), row.head.as_ref()) else {
                continue;
            };
            let Some(fold) = Fold::restore(row.kind, state) else { continue };
            let slot: Slot = Arc::new(Mutex::new(Published::new(fold, head.head.next_seq, head.head.time_ms)));
            if self.env.live.preload(&key, row.epoch, &slot) {
                held += 1;
            }
        }
        tracing::debug!(held, "the other devices' copies read back for the gateway");
    }

    /// What a round needs: the enrollment as the chain has it, the keys, and
    /// the hosts to follow — `None` while it may not run.
    pub(super) fn ready(&self) -> Option<(View, Arc<KeyRing>, Vec<Host>)> {
        if !self.env.switch.is_on() {
            return None;
        }
        let view = self.env.enrollment.view()?;
        let ring = self.env.keys.borrow().clone()?;
        if ring.account != view.account || ring.device != view.me {
            return None;
        }
        let hosts = followed(&view, &ring);
        Some((view, ring, hosts))
    }

    fn guard(&self) -> super::keys::Guard {
        let (switch, cancel) = (self.env.switch.clone(), self.env.cancel.clone());
        Box::new(move || !cancel.is_cancelled() && switch.is_on())
    }

    /// One connection, or the reason there is none: how long to wait after.
    pub(super) async fn round(&mut self, skew_backoff: &mut ClockSkewBackoff) -> CopiesWait {
        let Some((view, _ring, hosts)) = self.ready() else {
            self.drop_all();
            return CopiesWait::Normal(IDLE_EVERY);
        };
        self.env.live.set_hosts(&hosts.iter().map(|h| h.id.clone()).collect::<Vec<_>>());
        self.env.live.set_signers(&signers(&hosts));
        self.unpark_if_moved();
        if let Some(until) = self.quiet_until {
            let now = droppen_base::time::now_ms_u64();
            if now < until {
                return CopiesWait::Normal(Duration::from_millis(until - now).min(IDLE_EVERY));
            }
            self.quiet_until = None;
            self.parked = None;
        }
        if self.store.is_none() {
            // The store is created only once there is something to keep.
            if hosts.is_empty() && !super::store::path(&self.env.paths).exists() {
                self.set_status(|s| *s = Status::default());
                return CopiesWait::Normal(IDLE_EVERY);
            }
            match CopyStore::open(&self.env.paths, &view.account, &view.me, self.guard()) {
                Ok(store) => {
                    self.store = Some(store);
                    if self.purge(&hosts).is_err() {
                        self.drop_all();
                        return CopiesWait::Normal(IDLE_EVERY);
                    }
                    self.preload();
                }
                Err(error) => {
                    if error != super::store::OFF {
                        tracing::warn!(%error, "cannot open the other devices' copies");
                    }
                    self.drop_all();
                    return CopiesWait::Normal(IDLE_EVERY);
                }
            }
        }
        if self.purge(&hosts).is_err() {
            self.drop_all();
            return CopiesWait::Normal(IDLE_EVERY);
        }
        if hosts.is_empty() {
            self.session = None;
            self.set_status(|s| *s = Status::default());
            return CopiesWait::Normal(IDLE_EVERY);
        }
        // This computer's identity key was renewed and the link has not
        // restarted with the new one yet: no sign-in with the retired key
        // (`docs/host-identity-rotation.md` §3.8).
        if !super::holds_named_keys(&view.chain, &view.me, &self.env.identity) {
            self.session = None;
            self.set_status(|s| s.error = Some("waiting for this device's renewed identity key".into()));
            return CopiesWait::Normal(IDLE_EVERY);
        }
        // A staged identity key is kept and the link has not shown the key in
        // use is still current: the chain here may be stale.
        if self.env.may_sign_in.as_ref().is_some_and(|may| !may()) {
            self.session = None;
            self.set_status(|s| s.error = Some("waiting for the link to sign in (an identity key renewal is staged)".into()));
            return CopiesWait::Normal(IDLE_EVERY.min(Duration::from_secs(5)));
        }
        let hub = match HubUrl::parse(&view.hub) {
            Ok(hub) => hub,
            Err(error) => {
                self.set_status(|s| s.error = Some(error));
                return CopiesWait::Normal(IDLE_EVERY);
            }
        };
        let http = self
            .http
            .get_or_insert_with(|| {
                super::traffic::install_client_tap();
                droppen_base::outbound::plain_client(Some(Duration::from_secs(15))).expect("http client")
            })
            .clone();
        let token = match self.signed_in(&http, &hub, &view).await {
            Ok(token) => token,
            Err(wait) => return wait,
        };
        let session = Zeroizing::new(token.read().expect("token").to_string());
        let link = match droppen_client::link::connect_device(&hub, &view.account, &view.me, self.env.identity.signing_key(), &session).await {
            Ok(link) => Arc::new(link),
            Err(ConnectError::Refused { code, server_time_ms, .. }) if code == "clock_skew" => return self.clock_skew(server_time_ms),
            Err(ConnectError::Refused { code, .. }) => return CopiesWait::Normal(self.refused(&view, &code)),
            Err(ConnectError::Failed(error)) => return CopiesWait::Normal(self.failed(error)),
        };
        drop(session);
        skew_backoff.reset();
        let started = std::time::Instant::now();
        self.set_status(|s| {
            s.connected = true;
            s.error = None;
        });
        tracing::info!(hosts = hosts.len(), "following the other devices' copies");
        let pages = PageSource { http, hub, token };
        let ended = self.live(&view, hosts, link.clone(), pages).await;
        self.set_status(|s| s.connected = false);
        if started.elapsed() >= STABLE_AFTER {
            self.backoff.reset();
        }
        match ended {
            Ended::Cancelled | Ended::Rebind => CopiesWait::Normal(Duration::ZERO),
            Ended::Off => {
                tracing::info!("the aggregator was turned off, or its copies deleted: dropping what it held");
                self.drop_all();
                CopiesWait::Normal(IDLE_EVERY)
            }
            Ended::ClockSkew { local_ms, server_time_ms } => CopiesWait::ClockSkew { local_ms, server_time_ms },
            Ended::Unauthorized => {
                // A new session, after the backoff: a hub that keeps refusing is not hammered.
                self.session = None;
                CopiesWait::Normal(self.failed("the hub did not take this device's session for a page".into()))
            }
            Ended::Again(why) => CopiesWait::Normal(self.failed(why)),
        }
    }

    /// The hub refused sign-in due to clock skew: keep the session and copies intact.
    fn clock_skew(&self, server_time_ms: Option<u64>) -> CopiesWait {
        let local_ms = droppen_base::time::now_ms_u64();
        let hint = format_skew_hint(local_ms, server_time_ms);
        self.set_status(|s| s.error = Some(format!("clock skew refused by the hub: {hint}")));
        CopiesWait::ClockSkew { local_ms, server_time_ms }
    }

    /// A connection that failed: back off.
    fn failed(&mut self, why: String) -> Duration {
        let wait = self.backoff.after(Duration::ZERO);
        tracing::debug!(error = %why, "the copies' connection to the hub failed; trying again in {wait:?}");
        self.set_status(|s| s.error = Some(why));
        wait
    }

    /// The hub refused this device (`code`).
    pub(super) fn refused(&mut self, view: &View, code: &str) -> Duration {
        match code {
            "denied" => {
                self.session = None;
                self.failed("the hub did not take this device's session".into())
            }
            "removed" | "device_removed" => self.removed(view),
            "host_devices_off" => {
                self.quiet_until = Some(droppen_base::time::now_ms_u64() + REFUSED_EVERY.as_millis() as u64);
                self.set_status(|s| s.error = Some("the hub lets no device that runs AI act as a device now".into()));
                REFUSED_EVERY.min(IDLE_EVERY)
            }
            "rotation_pending" => {
                // This computer's identity renewal is pending: parked until
                // the chain moves (the renewal written) or REFUSED_EVERY —
                // never a removal, nothing deleted, and not retried on the
                // back-off meanwhile (R6 review).
                tracing::info!(device = %view.me, "the hub suspends the device role while this computer's identity renewal is pending: parked until the chain moves");
                self.session = None;
                self.parked = Some(*self.env.chain.borrow());
                self.quiet_until = Some(droppen_base::time::now_ms_u64() + REFUSED_EVERY.as_millis() as u64);
                self.set_status(|s| {
                    s.error = Some("the hub suspends this device's device role while its identity renewal is pending (rotation_pending)".into())
                });
                IDLE_EVERY
            }
            other => self.failed(format!("the hub refused: {other}")),
        }
    }

    /// Parked after `rotation_pending` and the chain moved since: the quiet ends.
    pub(super) fn unpark_if_moved(&mut self) {
        if self.parked.is_some_and(|v| v != *self.env.chain.borrow()) {
            self.parked = None;
            self.quiet_until = None;
        }
    }

    /// The hub says this device was removed: what it held of the others goes
    /// now (the chain, not the hub, removes it for good; security review of
    /// S1-4, S2).
    fn removed(&mut self, view: &View) -> Duration {
        tracing::warn!(device = %view.me, "the hub says this device was removed: deleting the other devices' copies here");
        self.drop_all();
        if let Err(error) = super::forget_all(&self.env.paths) {
            tracing::error!(%error, "cannot delete the other devices' copies");
        }
        self.quiet_until = Some(droppen_base::time::now_ms_u64() + REMOVED_EVERY.as_millis() as u64);
        IDLE_EVERY
    }

    /// The device session, minted when there is none or it expires soon.
    pub(super) async fn signed_in(
        &mut self,
        http: &reqwest::Client,
        hub: &HubUrl,
        view: &View,
    ) -> Result<Arc<RwLock<Zeroizing<String>>>, CopiesWait> {
        let now = droppen_base::time::now_ms_u64();
        if let Some((token, expires)) = &self.session {
            if *expires > now + RENEW_BEFORE_MS {
                return Ok(token.clone());
            }
        }
        match droppen_client::session::mint(http, hub, &view.account, &view.me, self.env.identity.signing_key(), now).await {
            Ok(minted) => {
                let expires = minted.expires_ms.unwrap_or(now + 60 * 60 * 1000);
                let token = match self.session.take() {
                    Some((held, _)) => {
                        *held.write().expect("token") = minted.token;
                        held
                    }
                    None => Arc::new(RwLock::new(minted.token)),
                };
                self.session = Some((token.clone(), expires));
                Ok(token)
            }
            Err(error) => {
                if let Some(server_time_ms) = super::hub::http_clock_skew(&error) {
                    return Err(self.clock_skew(server_time_ms));
                }
                if let HttpError::Status { status, body, .. } = &error {
                    if status.as_u16() == 403 {
                        return Err(CopiesWait::Normal(self.refused(view, body["error"].as_str().unwrap_or("forbidden"))));
                    }
                }
                Err(CopiesWait::Normal(self.failed(match error {
                    HttpError::Network(e) => e.without_url().to_string(),
                    other => other.to_string(),
                })))
            }
        }
    }

    /// Delete the rows of every host not followed now: `Err` when writing
    /// was refused.
    pub(super) fn purge(&mut self, hosts: &[Host]) -> Result<(), ()> {
        let Some(store) = self.store.as_mut() else { return Ok(()) };
        match store.retain_hosts(|h| hosts.iter().any(|f| f.id == h)) {
            Ok(gone) => {
                if !gone.is_empty() {
                    tracing::info!(?gone, "deleted the copies of devices this one no longer follows");
                }
                Ok(())
            }
            Err(error) if error == super::store::OFF => Err(()),
            Err(error) => {
                tracing::warn!(%error, "cannot delete the copies of devices this one no longer follows");
                Ok(())
            }
        }
    }

    /// Follow on `link` until it ends.
    async fn live(&mut self, view: &View, hosts: Vec<Host>, link: Arc<Link>, pages: PageSource) -> Ended {
        let mut live = match Live::load(self, view, hosts, link, pages) {
            Ok(live) => live,
            Err(ended) => return ended,
        };
        // The chain or the keys may have moved while it connected: no host
        // narrowed meanwhile is subscribed with its keys.
        if let Err(ended) = live.rehost(self) {
            return ended;
        }
        let mut flush = tokio::time::interval(FLUSH_EVERY);
        flush.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut ticks = 0u64;
        let ended = loop {
            live.replan(self);
            if let Err(ended) = live.report(self) {
                break ended;
            }
            tokio::select! {
                update = live.rx.recv() => {
                    let Some((signer, update)) = update else { break Ended::Again("closed".into()) };
                    if let Err(ended) = live.on_update_from(self, Some(signer), update) {
                        break ended;
                    }
                }
                control = live.link.next_control(Duration::from_secs(3600)) => {
                    if let Some(control) = control {
                        live.on_control(self, &control);
                    }
                }
                () = live.link.closed() => break Ended::Again("the hub closed the connection".into()),
                _ = flush.tick() => {
                    if let Err(ended) = live.flush(self, false) {
                        break ended;
                    }
                    ticks += 1;
                    if ticks.is_multiple_of(5) {
                        if let Err(ended) = live.tick(self).await {
                            break ended;
                        }
                    }
                }
                changed = self.env.keys.changed() => {
                    if changed.is_err() {
                        break Ended::Cancelled;
                    }
                    if let Err(ended) = live.rehost(self) {
                        break ended;
                    }
                }
                changed = self.env.chain.changed() => {
                    if changed.is_err() {
                        break Ended::Cancelled;
                    }
                    if let Err(ended) = live.rehost(self) {
                        break ended;
                    }
                }
                // A page opened a session, or let one go: the plan again (at the top).
                changed = self.interest.changed() => {
                    if changed.is_err() {
                        break Ended::Cancelled;
                    }
                }
                () = self.env.cancel.cancelled() => break Ended::Cancelled,
            }
        };
        // Nobody's presence is known without the connection.
        self.env.live.presence_unknown();
        // What was folded and not written yet: written now, if it still may be.
        if !matches!(ended, Ended::Off | Ended::Cancelled) {
            let _ = live.flush(self, true);
        }
        live.stop_all();
        ended
    }
}
