//! One connection: the streams followed on it, what they tell, what is written.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use droppen_client::follow::Floor;
use droppen_client::link::Link;
use droppen_client::streams::IndexCopy;
use droppen_proto::record::{SignedHead, StreamId};
use serde_json::Value;
use tokio::sync::mpsc;

use super::follow::{follow_stream, Start, Task};
use super::state::{Copies, CopiesWait, Ended, Stored, Sub};
use super::{resume_key, signers, AggregatorCopy, Copied, Host, PageSource, Report, Update};
use super::{REBUILD_MAX, REBUILD_MIN, SESSION_WRITE_EVERY, SILENT_FOR};
use crate::aggregator::access::{self, Want};
use crate::aggregator::store::{CopyStore, Kind, Row};
use crate::aggregator::View;

/// One connection's state.
pub(super) struct Live {
    pub(super) view: View,
    pub(super) hosts: Vec<Host>,
    pub(super) link: Arc<Link>,
    pub(super) pages: PageSource,
    pub(super) tx: mpsc::UnboundedSender<Report>,
    pub(super) rx: mpsc::UnboundedReceiver<Report>,
    pub(super) subs: HashMap<StreamId, Sub>,
    /// Which names exist (from `stream_synced`).
    pub(super) exists: HashMap<StreamId, bool>,
    /// What is stored, by (host, kind, name).
    pub(super) stored: HashMap<(String, Kind, String), Stored>,
    /// Each host's index as copied, for its sessions.
    pub(super) indexes: BTreeMap<String, IndexCopy>,
    /// Written at the next flush, by (host, kind, name).
    pub(super) pending: HashMap<(String, Kind, String), Row>,
    /// When (ms) each row was last written in this connection.
    pub(super) written: HashMap<(String, Kind, String), u64>,
    /// Heads of unchanged copies to write (a heartbeat: how current they are).
    pub(super) touches: HashMap<(String, Kind, String), (StreamId, SignedHead, [u8; 32])>,
    pub(super) online: BTreeMap<String, Option<bool>>,
    pub(super) reported: Option<BTreeMap<String, AggregatorCopy>>,
}

impl Live {
    pub(super) fn load(c: &mut Copies, view: &View, hosts: Vec<Host>, link: Arc<Link>, pages: PageSource) -> Result<Self, Ended> {
        let rows = c.store.as_ref().ok_or(Ended::Off)?.rows().map_err(|e| Ended::Again(e.to_string()))?;
        let (tx, rx) = mpsc::unbounded_channel();
        let mut live = Live {
            view: view.clone(),
            hosts,
            link,
            pages,
            tx,
            rx,
            subs: HashMap::new(),
            exists: HashMap::new(),
            stored: HashMap::new(),
            indexes: BTreeMap::new(),
            pending: HashMap::new(),
            written: HashMap::new(),
            touches: HashMap::new(),
            online: BTreeMap::new(),
            reported: None,
        };
        for row in rows {
            if row.kind == Kind::Index {
                if let Some(index) = row.state.as_deref().and_then(|s| serde_json::from_str::<IndexCopy>(s).ok()) {
                    live.indexes.insert(row.host.clone(), index);
                }
            }
            if row.too_large {
                // Not fetched again after a restart.
                c.too_large.insert(row.stream);
            } else {
                live.exists.insert(row.stream, true);
            }
            live.stored.insert(
                (row.host.clone(), row.kind, row.name.clone()),
                Stored {
                    stream: row.stream,
                    epoch: row.epoch,
                    at_ms: row.head.as_ref().map(|h| h.head.time_ms),
                    too_large: row.too_large,
                    floor: row.head.as_ref().map(Floor::of),
                },
            );
        }
        Ok(live)
    }

    fn host(&self, id: &str) -> Option<&Host> {
        self.hosts.iter().find(|h| h.id == id)
    }

    /// Whether an update about `want` still counts: its stream is followed
    /// now, as that very want, for a host followed now — and, from a stream
    /// task (`signer`: the host key it verifies under), under the host's
    /// identity key now: a renewal cancels the old tasks and
    /// follows the same want again, and what the old ones had queued is
    /// theirs, not the new ones'.
    fn admits(&self, want: &Want, signer: Option<[u8; 32]>) -> bool {
        self.subs.get(&want.stream).is_some_and(|s| &s.want == want)
            && self
                .host(&want.host)
                .is_some_and(|h| signer.is_none_or(|k| k == h.machine_key))
    }

    /// The chain or the keys changed: the same enrollment carries on with
    /// the hosts it may follow now; another starts over.
    pub(super) fn rehost(&mut self, c: &mut Copies) -> Result<(), Ended> {
        let Some((view, _ring, hosts)) = c.ready() else {
            return Err(Ended::Rebind);
        };
        if view.account != self.view.account || view.me != self.view.me || view.hub != self.view.hub {
            return Err(Ended::Rebind);
        }
        let gone: Vec<String> = self
            .hosts
            .iter()
            .filter(|h| !hosts.iter().any(|n| n.id == h.id))
            .map(|h| h.id.clone())
            .collect();
        let rekeyed: Vec<String> = hosts
            .iter()
            .filter(|n| self.host(&n.id).is_some_and(|h| h.keys != n.keys || h.machine_key != n.machine_key))
            .map(|n| n.id.clone())
            .collect();
        self.view = view;
        self.hosts = hosts;
        c.env.live.set_hosts(&self.hosts.iter().map(|h| h.id.clone()).collect::<Vec<_>>());
        // Before any old task is cancelled: from now on the gateway shows
        // nothing verified under a key a host renewed away from.
        c.env.live.set_signers(&signers(&self.hosts));
        // Presence of devices no longer in the account goes.
        let chain = &self.view.chain;
        self.online.retain(|id, _| chain.machine(id).is_some());
        // A device followed from now on: its presence as the hub last said it.
        for host in &self.hosts {
            if let Some(online) = self.online.get(&host.id) {
                c.env.live.set_presence(&host.id, *online);
            }
        }
        if !gone.is_empty() {
            // Narrowed, removed, no longer running AI: its copies go now.
            self.subs.retain(|_, sub| {
                let keep = !gone.contains(&sub.want.host);
                if !keep {
                    sub.stop.cancel();
                }
                keep
            });
            self.pending.retain(|(host, ..), _| !gone.contains(host));
            self.stored.retain(|(host, ..), _| !gone.contains(host));
            for host in &gone {
                self.indexes.remove(host);
            }
            self.written.retain(|(host, ..), _| !gone.contains(host));
            let hosts = self.hosts.clone();
            c.purge(&hosts).map_err(|()| Ended::Off)?;
        }
        // New keys (a rotation): its streams again, under them.
        for host in rekeyed {
            for sub in self.subs.values().filter(|s| s.want.host == host) {
                sub.stop.cancel();
            }
            self.subs.retain(|_, s| s.want.host != host);
        }
        Ok(())
    }

    /// Start what is wanted and not followed; stop what is followed and not
    /// wanted; delete the session rows no longer among the newest.
    pub(super) fn replan(&mut self, c: &mut Copies) {
        let hosts: Vec<access::Host<'_>> = self.hosts.iter().map(|h| access::Host { id: &h.id, keys: &h.keys.0 }).collect();
        let wants = access::plan(&hosts, &self.indexes, &self.exists, &c.env.live.opened());
        let wanted: HashSet<StreamId> = wants.iter().map(|w| w.stream).collect();
        // What is known of streams no longer followed goes.
        c.failures.retain(|stream, _| wanted.contains(stream));
        let stored_streams: HashSet<StreamId> = self.stored.values().map(|s| s.stream).collect();
        self.exists.retain(|stream, _| wanted.contains(stream) || stored_streams.contains(stream));
        self.subs.retain(|stream, sub| {
            let keep = wanted.contains(stream);
            if !keep {
                sub.stop.cancel();
            }
            keep
        });
        // Sessions no longer among a host's newest (once its index is known): their rows go.
        let keep_sessions: HashSet<(&str, &str)> = wants
            .iter()
            .filter(|w| w.kind == Kind::Session)
            .map(|w| (w.host.as_str(), w.name.as_str()))
            .collect();
        // What memory holds of them goes too, unless a page is reading it.
        c.env
            .live
            .retain_sessions(|k| !self.indexes.contains_key(&k.host) || keep_sessions.contains(&(k.host.as_str(), k.name.as_str())));
        let stale: Vec<(String, Kind, String)> = self
            .stored
            .keys()
            .filter(|(host, kind, name)| {
                *kind == Kind::Session && self.indexes.contains_key(host) && !keep_sessions.contains(&(host.as_str(), name.as_str()))
            })
            .cloned()
            .collect();
        for key in stale {
            // Whatever the store says, nothing of it is written any more.
            self.pending.remove(&key);
            self.touches.remove(&key);
            if let Some(store) = c.store.as_mut() {
                match store.delete(&key.0, key.1, &key.2) {
                    Ok(_) => {
                        self.stored.remove(&key);
                    }
                    Err(error) => tracing::debug!(%error, host = %key.0, "cannot delete a session copy"),
                }
            }
        }
        let now = droppen_base::time::now_ms_u64();
        for want in wants {
            if self.subs.contains_key(&want.stream) || c.too_large.contains(&want.stream) {
                continue;
            }
            if c.failures.get(&want.stream).is_some_and(|(at, _)| *at > now) {
                continue;
            }
            let Some(host) = self.host(&want.host) else { continue };
            let (machine_key, retired, keys) = (host.machine_key, host.retired.clone(), host.keys.clone());
            // A failed stream is read again from the start; any other from its cursor.
            let key = (want.host.clone(), want.kind, want.name.clone());
            let stored = self.stored.get(&key).filter(|s| s.stream == want.stream && !s.too_large);
            // Never below what was released, also when read again from the start.
            let floor = stored.and_then(|s| s.floor);
            // After a failure the stream is read again from its cursor first
            // (once), and only then from the start, under the floor.
            let tries = c.failures.get(&want.stream).map_or(0, |(_, tries)| *tries);
            let start = match (tries < 2, stored, c.store.as_ref()) {
                (true, Some(_), Some(store)) => match store.row(&key.0, key.1, &key.2) {
                    Ok(Some(Row {
                        head: Some(head),
                        state: Some(state),
                        stream,
                        head_key,
                        ..
                    })) if stream == want.stream => Start::Resume {
                        head,
                        state,
                        head_key: resume_key(host, head_key),
                    },
                    _ => Start::Fresh { floor },
                },
                _ => Start::Fresh { floor },
            };
            let stop = c.env.cancel.child_token();
            tokio::spawn(follow_stream(
                Task {
                    want: want.clone(),
                    machine_key,
                    retired,
                    keys,
                    start,
                    link: self.link.clone(),
                    pages: self.pages.clone(),
                    tx: self.tx.clone(),
                    live: c.env.live.clone(),
                },
                stop.clone(),
            ));
            self.subs.insert(want.stream, Sub { want, stop });
        }
    }

    /// A stream task's update, verifying under `signer` (`None`: from no
    /// task, as in tests and the store).
    pub(super) fn on_update_from(&mut self, c: &mut Copies, signer: Option<[u8; 32]>, update: Update) -> Result<(), Ended> {
        match update {
            Update::State(copied) => {
                let Copied {
                    want,
                    head,
                    head_key,
                    at_ms,
                    state,
                    index,
                } = *copied;
                if !self.admits(&want, signer) {
                    return Ok(());
                }
                self.exists.insert(want.stream, true);
                c.failures.remove(&want.stream);
                let key = (want.host.clone(), want.kind, want.name.clone());
                // An index or status under an older name than the one kept: not kept.
                if want.kind != Kind::Session && self.stored.get(&key).is_some_and(|s| s.epoch > want.epoch && !s.too_large) {
                    return Ok(());
                }
                if let Some(index) = index {
                    self.indexes.insert(want.host.clone(), index);
                }
                self.stored.insert(
                    key.clone(),
                    Stored {
                        stream: want.stream,
                        epoch: want.epoch,
                        at_ms,
                        too_large: false,
                        floor: head.as_ref().map(Floor::of),
                    },
                );
                // The key this head was verified under, as its stream task
                // tells it: the key it is checked with again when the copy
                // carries on. Not merely the key the task verifies new heads
                // under: a position resumed from before the host renewed its
                // key, told before the host signed a newer one, is the
                // retired key's — kept as the new key's, the next resume
                // refused it and read the stream again from the start,
                // without its floor (final review of the agent's renewal).
                let head_key = head_key.or(signer).or_else(|| self.host(&want.host).map(|h| h.machine_key));
                self.pending.insert(
                    key,
                    Row {
                        host: want.host,
                        kind: want.kind,
                        name: want.name,
                        stream: want.stream,
                        epoch: want.epoch,
                        head,
                        head_key,
                        state: Some(state),
                        too_large: false,
                        updated_ms: droppen_base::time::now_ms_u64(),
                    },
                );
            }
            Update::Missing { want } => {
                if self.admits(&want, signer) {
                    self.exists.insert(want.stream, false);
                }
            }
            Update::Fresh { want, head, at_ms } => {
                if !self.admits(&want, signer) {
                    return Ok(());
                }
                let key = (want.host.clone(), want.kind, want.name.clone());
                let Some(stored) = self.stored.get_mut(&key).filter(|s| s.stream == want.stream && !s.too_large) else {
                    return Ok(());
                };
                stored.at_ms = at_ms.or(stored.at_ms);
                let floor = Floor::of(&head);
                stored.floor = Some(stored.floor.map_or(floor, |f| Floor {
                    next_seq: f.next_seq.max(floor.next_seq),
                    time_ms: f.time_ms.max(floor.time_ms),
                }));
                // A copy waiting to be written takes the newer head; one
                // already written gets only its head and time moved.
                let Some(head_key) = signer.or_else(|| self.host(&want.host).map(|h| h.machine_key)) else {
                    return Ok(());
                };
                match self.pending.get_mut(&key) {
                    // Only at the place the waiting state stands.
                    Some(row) => {
                        if row.head.as_ref().is_some_and(|h| h.head.next_seq == head.head.next_seq) {
                            row.head = Some(head);
                            row.head_key = Some(head_key);
                        }
                    }
                    None => {
                        self.touches.insert(key, (want.stream, head, head_key));
                    }
                }
            }
            Update::TooLarge { want } => {
                // From a stream still followed for a host still followed only
                // (a late update must not bring back a purged host's row).
                if !self.admits(&want, signer) {
                    return Ok(());
                }
                self.subs.remove(&want.stream);
                c.too_large.insert(want.stream);
                tracing::info!(host = %want.host, "a session copy is too large to keep");
                let key = (want.host.clone(), want.kind, want.name.clone());
                self.stored.insert(
                    key.clone(),
                    Stored {
                        stream: want.stream,
                        epoch: want.epoch,
                        at_ms: None,
                        too_large: true,
                        floor: None,
                    },
                );
                self.pending.insert(
                    key,
                    Row {
                        host: want.host,
                        kind: want.kind,
                        name: want.name,
                        stream: want.stream,
                        epoch: want.epoch,
                        head: None,
                        head_key: None,
                        state: None,
                        too_large: true,
                        updated_ms: droppen_base::time::now_ms_u64(),
                    },
                );
            }
            Update::Failed { want, error, unauthorized } => {
                // A task cancelled for its host's renewal fails on what the
                // new key signs: not the new task's failure.
                if signer.is_some_and(|k| self.host(&want.host).is_some_and(|h| h.machine_key != k)) {
                    return Ok(());
                }
                if self.subs.get(&want.stream).is_some_and(|s| s.want == want) {
                    self.subs.remove(&want.stream);
                }
                let (_, tries) = c.failures.get(&want.stream).copied().unwrap_or((0, 0));
                if tries == 0 {
                    // Its host may have renewed its identity key: the chain
                    // is synced once, and the stream read again under it.
                    if let Some(resync) = &c.env.resync {
                        resync();
                    }
                }
                let wait = (REBUILD_MIN * 2u32.saturating_pow(tries.min(10))).min(REBUILD_MAX);
                c.failures.insert(want.stream, (droppen_base::time::now_ms_u64() + wait.as_millis() as u64, tries + 1));
                tracing::warn!(host = %want.host, kind = want.kind.as_str(), %error, "a copy stopped; reading it again in {wait:?}");
                if unauthorized {
                    return Err(Ended::Unauthorized);
                }
            }
        }
        Ok(())
    }

    pub(super) fn on_control(&mut self, c: &Copies, v: &Value) {
        match v["t"].as_str() {
            Some("mail") => c.env.nudge.notify_one(),
            Some("presence") => {
                for m in v["machines"].as_array().into_iter().flatten() {
                    let Some(id) = m["id"].as_str() else { continue };
                    let online = match m["state"].as_str() {
                        Some("online") => Some(true),
                        Some("offline") => Some(false),
                        _ => None,
                    };
                    self.online.insert(id.to_string(), online);
                    c.env.live.set_presence(id, online);
                }
            }
            _ => {}
        }
    }

    /// Write what changed: a session at most every [`SESSION_WRITE_EVERY`]
    /// (unless `all`), anything else at once; never a row of a host no
    /// longer followed.
    pub(super) fn flush(&mut self, c: &mut Copies, all: bool) -> Result<(), Ended> {
        if !self.touches.is_empty() {
            let hosts: HashSet<&str> = self.hosts.iter().map(|h| h.id.as_str()).collect();
            let store = c.store.as_mut().ok_or(Ended::Off)?;
            for ((host, kind, name), (stream, head, head_key)) in self.touches.drain() {
                if !hosts.contains(host.as_str()) {
                    continue;
                }
                match store.touch(&host, kind, &name, &stream, &head, &head_key, droppen_base::time::now_ms_u64()) {
                    Ok(_) => {}
                    Err(error) if error == super::store::OFF => return Err(Ended::Off),
                    Err(error) => tracing::debug!(%error, %host, "cannot note how current a copy is"),
                }
            }
        }
        if self.pending.is_empty() {
            return Ok(());
        }
        let now = droppen_base::time::now_ms_u64();
        let every = SESSION_WRITE_EVERY.as_millis() as u64;
        let hosts: HashSet<&str> = self.hosts.iter().map(|h| h.id.as_str()).collect();
        let mut later = HashMap::new();
        let mut due = Vec::new();
        for (key, row) in self.pending.drain() {
            if !hosts.contains(row.host.as_str()) {
                continue;
            }
            let recent = self.written.get(&key).is_some_and(|at| now.saturating_sub(*at) < every);
            if row.kind == Kind::Session && recent && !all {
                later.insert(key, row);
            } else {
                due.push((key, row));
            }
        }
        self.pending = later;
        let store = c.store.as_mut().ok_or(Ended::Off)?;
        for (key, row) in due {
            match store.put(&row) {
                Ok(()) => {
                    self.written.insert(key, now);
                }
                Err(error) if error == super::store::OFF => return Err(Ended::Off),
                Err(error) => tracing::warn!(%error, host = %row.host, kind = row.kind.as_str(), "cannot keep a copy"),
            }
        }
        Ok(())
    }

    /// Every second: still allowed, still connected, still signed in.
    pub(super) async fn tick(&mut self, c: &mut Copies) -> Result<(), Ended> {
        if !c.store.as_ref().is_some_and(CopyStore::usable) {
            return Err(Ended::Off);
        }
        if self.link.silent_ms() > SILENT_FOR.as_millis() as u64 {
            return Err(Ended::Again("the hub has not answered for a minute".into()));
        }
        let http = self.pages.http.clone();
        let hub = self.pages.hub.clone();
        match c.signed_in(&http, &hub, &self.view.clone()).await {
            Ok(token) => self.pages.token = token,
            Err(CopiesWait::ClockSkew { local_ms, server_time_ms }) => return Err(Ended::ClockSkew { local_ms, server_time_ms }),
            Err(CopiesWait::Normal(_)) => return Err(Ended::Again("the device session could not be renewed".into())),
        }
        Ok(())
    }

    /// Report what is held, when it changed.
    pub(super) fn report(&mut self, c: &Copies) -> Result<(), Ended> {
        let mut hosts: BTreeMap<String, AggregatorCopy> = BTreeMap::new();
        for host in &self.hosts {
            let index = self.indexes.get(&host.id);
            let status = self.stored.get(&(host.id.clone(), Kind::Status, String::new()));
            hosts.insert(
                host.id.clone(),
                AggregatorCopy {
                    index_rows: index.map(|i| i.rows.len() as u64),
                    index_as_of_ms: index.and_then(|i| i.as_of),
                    status_at_ms: status.and_then(|s| s.at_ms),
                    sessions: self
                        .stored
                        .iter()
                        .filter(|((h, k, _), s)| h == &host.id && *k == Kind::Session && !s.too_large)
                        .count() as u64,
                    online: self.online.get(&host.id).copied().flatten(),
                },
            );
        }
        if self.reported.as_ref() != Some(&hosts) {
            c.set_status(|s| s.hosts = hosts.clone());
            self.reported = Some(hosts);
        }
        Ok(())
    }

    pub(super) fn stop_all(&mut self) {
        for sub in self.subs.values() {
            sub.stop.cancel();
        }
        self.subs.clear();
    }
}
