//! Periodic sync rounds, manifest re-signing, session listing, migration, retention window, and space eviction.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

use droppen_base::time::now_ms_u64;
use droppen_proto::frame::Frame;
use droppen_proto::record::{self, StreamId, FMT_INDEX_V1};
use droppen_proto::stream::INDEX_SOURCE;

use super::content;
use super::naming;
use super::plan::{index_plan, iso_ms, ms_iso, short};
use super::retention;
use super::source::{ListedSession, SessionRow};
use super::store::{IndexDiff, Kind, Row, Store};
use super::writer::Step;
use super::{Sync, LIST_EVERY, MAX_IN_FLIGHT, STATUS_EVERY};

/// Where `streams.db` keeps the identity key (hex) the writer last signed with.
const SIGNER_KEY: &str = "signer";
/// Where it keeps [`Sync::resign`] (a JSON list of hex stream ids).
const RESIGN_KEY: &str = "resign";
/// At most this many manifests are signed again a round.
const RESIGN_PER_ROUND: usize = 4;

/// The manifests to sign again when the writer starts with `signer`: after
/// an identity renewal (`docs/host-identity-rotation.md` §5.4) every stream
/// with a manifest — readers take one from the hub only under the
/// machine's current key — plus whatever an earlier run left unsigned.
/// Remembers `signer` as the key in use.
pub(super) fn manifests_to_resign(store: &Store, signer: &[u8; 32]) -> HashSet<StreamId> {
    let mut resign: HashSet<StreamId> = store
        .get_kv(RESIGN_KEY)
        .and_then(|v| serde_json::from_str::<Vec<String>>(&v).ok())
        .unwrap_or_default()
        .iter()
        .filter_map(|s| droppen_base::text::unhex32(s).map(StreamId))
        .collect();
    let signer_hex = droppen_base::text::hex(signer);
    match store.get_kv(SIGNER_KEY) {
        Some(before) if before != signer_hex => {
            let manifests: Vec<StreamId> = store.all().into_iter().filter(|r| r.manifest_upto.is_some()).map(|r| r.stream).collect();
            tracing::info!(
                streams = manifests.len(),
                "this machine's identity key was renewed: signing every stream's manifest again with the new one"
            );
            resign.extend(manifests);
            save_resign(store, &resign);
        }
        _ => {}
    }
    store.set_kv(SIGNER_KEY, &signer_hex);
    resign
}

pub(super) fn save_resign(store: &Store, resign: &HashSet<StreamId>) {
    let list: Vec<String> = resign.iter().map(|s| droppen_base::text::hex(&s.0)).collect();
    store.set_kv(RESIGN_KEY, &serde_json::to_string(&list).unwrap_or_else(|_| "[]".into()));
}

impl Sync {
    pub(super) async fn round(&mut self) {
        if self.out.is_none() {
            return;
        }
        if self.mk().is_none() {
            self.load_keys();
            if self.mk().is_none() {
                return;
            }
        }
        // Appends written ahead first: new writes do not keep them waiting.
        self.resend_refused();
        let now = Instant::now();
        if self.last_list.is_none_or(|t| now.duration_since(t) >= LIST_EVERY) {
            self.last_list = Some(now);
            let listed = self.list_round().await;
            // Named per epoch, re-encryption is the list round's migration.
            if !self.reencrypt.is_empty() && !self.streams2 {
                self.reencrypt_round(&listed).await;
            }
        }
        if self.last_status.is_none_or(|t| now.duration_since(t) >= STATUS_EVERY) {
            self.last_status = Some(now);
            self.status_round().await;
        }
        self.heartbeats();
        self.compactions().await;
        self.resign_round();
    }

    /// Sign again, a few at a time, the manifests another identity key
    /// signed ([`Sync::resign`]): the same position and pages, the new key's
    /// signatures — the pages are not sent again. A stream with records past
    /// its manifest gets a checkpoint instead (signed with the key in use),
    /// one without a manifest nothing (its heads are signed anew by the
    /// heartbeat).
    fn resign_round(&mut self) {
        if self.resign.is_empty() {
            return;
        }
        let mut sent = 0;
        let mut done = Vec::new();
        for stream in self.resign.iter().copied().collect::<Vec<_>>() {
            if sent >= RESIGN_PER_ROUND || self.writer.in_flight() >= MAX_IN_FLIGHT {
                break;
            }
            let Some(row) = self.writer.store.get(&stream) else {
                done.push(stream);
                continue;
            };
            if !self.ready(&row) {
                continue;
            }
            if row.manifest_upto != Some(row.next_seq) {
                if row.manifest_upto.is_some() {
                    self.compact_now.insert(stream);
                }
                done.push(stream);
                continue;
            }
            match self.writer.resign(&row, now_ms_u64()) {
                Some(frame) => {
                    self.send(frame);
                    sent += 1;
                }
                None => done.push(stream),
            }
        }
        for stream in done {
            self.resigned(&stream);
        }
    }

    /// `stream`'s manifest needs no signing again.
    pub(super) fn resigned(&mut self, stream: &StreamId) {
        if self.resign.remove(stream) {
            save_resign(&self.writer.store, &self.resign);
            if self.resign.is_empty() {
                tracing::info!("every stream's manifest is signed with this machine's identity key now");
            }
        }
    }

    /// Written-ahead appends the hub refused for now (`rate`, `unavailable`:
    /// Redis restarting; `quota`), or did not answer before the link went, go
    /// again, byte for byte, once their back-off is over — within the
    /// requests in flight and the byte budget, like any write.
    pub(super) fn resend_refused(&mut self) {
        for row in self.writer.store.all() {
            if self.writer.in_flight() >= MAX_IN_FLIGHT || !self.budget.available() {
                break;
            }
            if row.pending.is_some() && !self.writer.busy(&row.stream) && !self.backing_off(&row.stream) && !self.quota_waiting(&row.stream) {
                if let Some(frame) = self.writer.resend(&row) {
                    if let Frame::Append { records, .. } = &frame {
                        self.budget.spend(records.iter().map(|r| r.ct.len()).sum());
                    }
                    self.send(frame);
                }
            }
        }
    }

    // ------------------------------------------------------------ index and sessions

    /// The CLI a session stream's row is for, when this server lists it.
    pub(super) fn source_of<'r>(&self, row: &'r Row) -> Option<&'r str> {
        self.source.knows(&row.source).then_some(row.source.as_str())
    }

    pub(super) async fn list(&self) -> Vec<Box<dyn ListedSession>> {
        self.source.sessions(self.scope.external).await
    }

    /// Compare the session list with the copy; the sessions it listed
    /// (`source/id`; none when it could not run).
    pub(super) async fn list_round(&mut self) -> HashSet<String> {
        let Some(target) = self.name_target() else { return HashSet::new() };
        let Some(mk) = self.writer.key(target).copied() else {
            return HashSet::new();
        };
        let rows = self.list().await;
        let now = now_ms_u64();
        let listed: HashMap<String, &dyn ListedSession> = rows.iter().map(|r| (r.row_key(), r.as_ref())).collect();
        // Space first: what it deletes leaves the index in this same round.
        self.space_round(&listed, now);
        let held_out = self.held_out(&listed, now);
        let wanted = self.index_entries(&rows, &held_out, target, now);

        // The index, under the newest name it may have.
        if let Some(index) = self.named_row(Kind::Index, INDEX_SOURCE, target, &mk) {
            if self.ready(&index) && self.writer.in_flight() < MAX_IN_FLIGHT {
                let moving = !naming::acked(&index) && self.writer.store.all().iter().any(|r| r.kind == Kind::Index && r.stream != index.stream);
                if self.legacy_reencrypt(&index.stream) {
                    let _ = self.reencrypt_stream(&index).await;
                } else if moving {
                    // A new name: the whole index at once, as pages — a reader
                    // finding it never sees half of it.
                    if let Err(error) = self.checkpoint(&index, index_plan(&wanted, 0, true)) {
                        tracing::warn!(%error, "cannot name the index anew yet");
                    }
                } else {
                    let held = self.writer.store.index_rows();
                    let (ups, removed) = content::index_diff(&held, &wanted);
                    if !ups.is_empty() || !removed.is_empty() {
                        let steps: Vec<Step> = content::index_bodies(&ups, &removed, false, now)
                            .into_iter()
                            .map(|(body, upserts, removed)| Step {
                                fmt: FMT_INDEX_V1,
                                body,
                                cursor: String::new(),
                                diff: Some(IndexDiff { upserts, removed }),
                            })
                            .collect();
                        self.append(&index, &steps);
                    } else if naming::acked(&index) && retention::refresh_due(index.updated_ms, now) {
                        // Nothing changed for a day: `{"asOf"}`, so the hub (which
                        // expires streams by their last content write) keeps the
                        // index of a machine that is on but quiet.
                        self.append(
                            &index,
                            &[Step {
                                fmt: FMT_INDEX_V1,
                                body: content::as_of_body(now),
                                cursor: String::new(),
                                diff: None,
                            }],
                        );
                    }
                }
            }
        }

        // The sessions, newest first, each to its newest name.
        let scope = self.scope;
        let all = self.writer.store.all();
        let first = self.first_epoch();
        let sessions = naming::by_session(&all);
        let in_scope: Vec<&Box<dyn ListedSession>> = rows.iter().filter(|r| scope.admits(r, now) && !held_out.contains(&r.row_key())).collect();
        for summary in in_scope {
            if self.writer.in_flight() >= MAX_IN_FLIGHT || !self.budget.available() {
                break;
            }
            let group = sessions.get(&summary.row_key()).map_or(&[][..], Vec::as_slice);
            let row = match naming::current(group, first) {
                Some(row) => row.clone(),
                None => {
                    let Ok(stream) = record::stream_id(&mk, summary.source(), summary.id()) else {
                        continue;
                    };
                    self.row(stream, Kind::Session, summary.source(), summary.id(), self.name_for_new(target))
                }
            };
            let stream = row.stream;
            self.names.insert(stream, (summary.source().to_string(), summary.id().to_string()));
            // One to checkpoint first (the hub asked) appends after it.
            if !self.ready(&row) || self.compact_now.contains(&stream) {
                continue;
            }
            let Some(sig) = summary.signature().await else {
                continue;
            };
            if self.seen_sig.get(&stream) == Some(&sig) && !self.legacy_reencrypt(&stream) {
                continue;
            }
            // A new name beside an old one (a migration that did not get to
            // rebuild it): pages, so the index never points at half of it.
            let as_pages = group.len() > 1;
            if let Err(error) = self.session_round(&row, summary.as_ref(), &sig, as_pages).await {
                tracing::warn!(stream = %short(&stream), %error, "cannot copy a session yet");
                self.retry_at.insert(stream, Instant::now() + Duration::from_secs(30));
            }
        }

        self.window_round(&listed, &wanted, now);
        if self.streams2 && !self.reencrypt.is_empty() {
            self.migrate_round(&listed, &wanted, target, now).await;
        }
        listed.into_keys().collect()
    }

    /// The index's entries: the sessions in scope (less those held out for
    /// space), each — once a device reads epoch names — with the epoch its
    /// stream is named under (`se`).
    pub(super) fn index_entries(
        &self,
        rows: &[Box<dyn ListedSession>],
        held_out: &HashSet<String>,
        target: u32,
        now: u64,
    ) -> BTreeMap<String, String> {
        let mut wanted = content::index_rows(rows, &self.scope, now);
        wanted.retain(|key, _| !held_out.contains(key));
        if self.streams2 {
            let all = self.writer.store.all();
            let sessions = naming::by_session(&all);
            let first = self.first_epoch();
            for (key, json) in wanted.iter_mut() {
                let group = sessions.get(key).map_or(&[][..], Vec::as_slice);
                *json = naming::with_se(json, naming::entry_epoch(group, first, target));
            }
        }
        wanted
    }

    /// Move streams named before their target epoch (a rotation, or the first
    /// device that reads epoch names) to new names ([`naming`]): an old index
    /// or status goes once its successor is on the hub (the rounds make it);
    /// a session, once its due moment has come, is rebuilt under the new name
    /// from its transcript — a batch at a time, in shuffled order — and its
    /// old stream goes once the new one is acknowledged and the index points
    /// at it. Nothing goes for being missing from this round's list, which
    /// may be short ([`naming::migration_fate`]): a session it does not
    /// name keeps its old stream, for the window round to judge.
    async fn migrate_round(&mut self, listed: &HashMap<String, &dyn ListedSession>, wanted: &BTreeMap<String, String>, target: u32, now: u64) {
        use rand::seq::SliceRandom;
        let due = self
            .writer
            .store
            .get_kv(naming::MIGRATE_AT_KEY)
            .and_then(|v| v.parse::<u64>().ok())
            .is_none_or(|at| now >= at);
        let all = match self.writer.store.try_all() {
            Ok(all) => all,
            Err(error) => {
                tracing::warn!(%error, "cannot read streams.db: no stream moves this round");
                return;
            }
        };
        let entries = self.writer.store.try_index_rows().ok();
        let round = naming::Round {
            all: &all,
            first: self.first_epoch(),
            entries: entries.as_ref(),
            wanted,
            due,
        };
        let mut marked: Vec<(StreamId, u32)> = self.reencrypt.iter().map(|(s, t)| (*s, *t)).collect();
        marked.shuffle(&mut rand::thread_rng());
        for (old, to) in marked {
            let Some(row) = all.iter().find(|r| r.stream == old) else {
                self.reencrypt.remove(&old);
                self.writer.store.clear_reencrypt(&old);
                continue;
            };
            // A request still in flight for it would land after the delete.
            let idle = !self.writer.busy(&old) && row.pending.is_none();
            match naming::migration_fate(&round, row, to, idle) {
                naming::Fate::Unmark => {
                    // Named there already (it was marked for re-encryption before epoch names).
                    self.reencrypt.remove(&old);
                    self.writer.store.clear_reencrypt(&old);
                }
                naming::Fate::Retire => {
                    tracing::info!(stream = %short(&old), "its successor under the new name is on the hub: deleting the old stream");
                    self.delete_on_hub(&old);
                }
                naming::Fate::Keep => {}
                naming::Fate::Rebuild => {
                    if self.writer.in_flight() >= MAX_IN_FLIGHT || !self.budget.available() {
                        break;
                    }
                    let Some(summary) = listed.get(&format!("{}/{}", row.source, row.id)) else {
                        continue;
                    };
                    if let Err(error) = self.migrate_session(*summary, target).await {
                        tracing::warn!(stream = %short(&old), %error, "cannot move a session to its new name yet");
                    }
                }
            }
        }
    }

    /// Rebuild a session under its name in `target` from its transcript:
    /// manifest and pages from seq 0, under a fresh link.
    async fn migrate_session(&mut self, summary: &dyn ListedSession, target: u32) -> Result<(), String> {
        let mk = self.writer.key(target).copied().ok_or("no key for the target epoch")?;
        let stream = record::stream_id(&mk, summary.source(), summary.id()).map_err(|e| e.to_string())?;
        let row = self.row(stream, Kind::Session, summary.source(), summary.id(), Some(target));
        self.names.insert(stream, (summary.source().to_string(), summary.id().to_string()));
        let sig = summary.signature().await.ok_or("unreadable")?;
        let transcript = summary.transcript(&sig).await.ok_or("unreadable")?;
        self.rebuild_session(&row, &*transcript, &sig, 0, true)
    }

    /// Copies of sessions outside the window go (relay-and-plans §3.4): the
    /// agent first, a day before the hub's sweep would. A session listed and
    /// no longer in scope; one not listed at all only once its copy has not
    /// been written for the whole window (a list that came back short must
    /// not delete what is still there). Out of the index in the same round.
    fn window_round(&mut self, listed: &HashMap<String, &dyn ListedSession>, wanted: &BTreeMap<String, String>, now: u64) {
        let horizon = now.saturating_sub(self.scope.days.saturating_mul(retention::DAY_MS));
        let mut gone = Vec::new();
        for row in self.writer.store.all() {
            if gone.len() >= retention::DELETES_PER_ROUND {
                break;
            }
            let key = format!("{}/{}", row.source, row.id);
            if row.kind != Kind::Session || wanted.contains_key(&key) || self.writer.busy(&row.stream) {
                continue;
            }
            let outside = match listed.get(&key) {
                Some(summary) => !self.scope.admits(summary, now),
                None => row.updated_ms < horizon,
            };
            if outside {
                gone.push(row.stream);
            }
        }
        if !gone.is_empty() {
            tracing::info!(
                streams = gone.len(),
                window_days = self.scope.days,
                "deleting the copies of sessions outside the window"
            );
        }
        for stream in gone {
            self.delete_on_hub(&stream);
        }
    }

    /// Above 90% of the account's quota (as the hub said on this connection,
    /// less what was freed since), this machine's least recently updated
    /// session copies go — never the index or status, never one updated in
    /// the last day — until the estimate is down to 85% (relay-and-plans
    /// §3.5). Each is remembered, so it is not copied again until it changes.
    fn space_round(&mut self, listed: &HashMap<String, &dyn ListedSession>, now: u64) {
        if !self.plan_fresh {
            return;
        }
        let Some((plan, limit)) = self.plan.as_ref().and_then(|p| p.storage_bytes.map(|l| (p.clone(), l))) else {
            return;
        };
        let usage = retention::usage_estimate(&plan, self.freed);
        if usage as f64 <= limit as f64 * retention::EVICT_ABOVE {
            return;
        }
        let mut names: HashMap<StreamId, (String, String)> = HashMap::new();
        let mut candidates = Vec::new();
        for row in self.writer.store.all() {
            if row.kind != Kind::Session || self.writer.busy(&row.stream) {
                continue;
            }
            let key = format!("{}/{}", row.source, row.id);
            let updated_at = listed.get(&key).map(|s| s.updated_at().to_string());
            let updated_ms = updated_at.as_deref().and_then(iso_ms).unwrap_or(row.updated_ms);
            candidates.push(retention::Candidate {
                stream: row.stream,
                updated_ms,
                bytes: row.stream_bytes(),
            });
            names.insert(row.stream, (key, updated_at.unwrap_or_else(|| ms_iso(row.updated_ms))));
        }
        let chosen = retention::evictions(candidates, usage, limit, now);
        if chosen.is_empty() {
            return;
        }
        let bytes: u64 = chosen.iter().map(|c| c.bytes).sum();
        tracing::info!(
            sessions = chosen.len(),
            bytes,
            usage,
            limit,
            "the account's storage is nearly full: deleting this machine's least recently updated session copies"
        );
        for c in chosen {
            if let Some((key, updated_at)) = names.get(&c.stream) {
                self.writer.store.mark_evicted(key, updated_at, now);
            }
            self.delete_on_hub(&c.stream);
            self.freed = self.freed.saturating_add(c.bytes);
        }
    }

    /// The sessions deleted for space that stay out of the copy: those not
    /// updated since. One updated since comes back while there is room; one
    /// out of the window (or long gone) is forgotten.
    fn held_out(&mut self, listed: &HashMap<String, &dyn ListedSession>, now: u64) -> HashSet<String> {
        let mut out = HashSet::new();
        let horizon = now.saturating_sub(self.scope.days.saturating_mul(retention::DAY_MS));
        for (key, (updated_at, at_ms)) in self.writer.store.evicted() {
            match listed.get(&key) {
                Some(summary) if self.scope.admits(summary, now) => {
                    let changed = iso_ms(summary.updated_at()) > iso_ms(&updated_at);
                    if changed && retention::space_allows(self.plan.as_ref(), self.freed) {
                        tracing::info!(session = %key, "a session whose copy was deleted for space changed: copying it again");
                        self.writer.store.clear_evicted(&key);
                    } else {
                        out.insert(key);
                    }
                }
                Some(_) => self.writer.store.clear_evicted(&key),
                None if at_ms < horizon => self.writer.store.clear_evicted(&key),
                None => {
                    out.insert(key);
                }
            }
        }
        out
    }
}
