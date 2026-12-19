//! Event dispatch, hub acknowledgements and conflicts, key/epoch management, and migration scheduling.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use droppen_base::time::now_ms_u64;
use droppen_proto::frame::Frame;
use droppen_proto::record::{self, StreamId};
use serde_json::Value;

use super::naming;
use super::plan::short;
use super::retention::{self, HubPlan};
use super::store::{Kind, NewStream, Row};
use super::writer::Answer;
use super::{committed_only, quota_wait, Event, Sync, PLAN_KEY};

impl Sync {
    pub(super) async fn on_event(&mut self, event: Event) {
        match event {
            Event::Connected(out, text) => {
                self.out = Some(out);
                self.text = Some(text);
                // Re-encryption left unfinished: ask the hub again what it holds.
                if !self.reencrypt.is_empty() {
                    self.ask_stream_list();
                }
                self.writer.disconnected();
                self.beats.clear();
                self.load_keys();
                // Whatever was written ahead goes again, byte for byte (what
                // the requests in flight leave out, at the next rounds) — but
                // for an append the hub refused with `quota`, which waits its
                // time: the hub has not got it, and a link that comes and goes
                // would send it each time.
                self.resend_refused();
            }
            Event::Disconnected => {
                self.out = None;
                self.text = None;
                self.plan_fresh = false;
                self.writer.disconnected();
                // A checkpoint of a held stream the link took with it goes
                // again rather than at the next refusal.
                for stream in self.held.keys().copied().collect::<Vec<_>>() {
                    if self.writer.store.get(&stream).is_some_and(|r| r.pending.is_some() && r.tail_records > 0) {
                        self.compact_now.insert(stream);
                    }
                }
                for (_, task) in self.drafts.drain() {
                    task.abort();
                }
                self.watched.clear();
            }
            Event::Frame(Frame::Ack { ch, head, .. }) => {
                let answer = self.writer.on_ack(ch, head, now_ms_u64());
                self.answered(answer).await;
            }
            Event::Frame(Frame::Conflict { ch, head, .. }) => {
                let answer = self.writer.on_conflict(ch, head);
                self.answered(answer).await;
            }
            Event::Frame(_) => {}
            Event::KeysChanged { reencrypt } if self.streams2 => {
                self.load_keys();
                // A new epoch names the index and status anew at once (the
                // list and status rounds), and the sessions at a random moment
                // within hours — at once when it re-encrypts.
                self.schedule_migration(reencrypt);
                if reencrypt {
                    // Whatever the hub holds that this agent no longer knows: deleted.
                    self.ask_stream_list();
                }
                self.last_list = None;
                self.last_status = None;
                for (_, task) in self.drafts.drain() {
                    task.abort();
                }
                self.watch(self.watched.clone());
            }
            Event::KeysChanged { reencrypt } => {
                self.load_keys();
                if let (true, Some((epoch, _))) = (reencrypt, self.mk()) {
                    let streams: Vec<StreamId> = self.writer.store.all().iter().map(|r| r.stream).collect();
                    self.writer.store.mark_reencrypt(&streams, epoch);
                    self.reencrypt = self.writer.store.reencrypt_list().into_iter().collect();
                    tracing::info!(
                        streams = self.reencrypt.len(),
                        epoch,
                        "re-encrypting every stream under the new machine key"
                    );
                    // And whatever the hub holds that this agent no longer
                    // knows (a store reset, a session long gone): deleted.
                    self.ask_stream_list();
                }
                // The status says which epoch it is in by being in it; re-gather now.
                self.last_status = None;
                // Drafts restart sealed under the newest key.
                for (_, task) in self.drafts.drain() {
                    task.abort();
                }
                self.watch(self.watched.clone());
            }
            Event::DisplayName(name) => {
                self.display_name = name;
                self.last_status = None;
            }
            Event::Alarms(alarms) => {
                self.alarms = alarms;
                self.last_status = None;
            }
            Event::Changes(changes) => {
                self.changes = changes;
                self.last_status = None;
            }
            Event::Controllers => self.last_status = None,
            Event::ReadsEpochNames => {
                if self.streams2 {
                    return;
                }
                tracing::info!("a device reads streams named per key epoch (streams/2): naming them so from now on");
                self.streams2 = true;
                self.writer.store.set_kv(naming::STREAMS2_KEY, "1");
                // Names from the first epoch (all of them, so far) move to the
                // newest one's, like after a rotation.
                self.schedule_migration(false);
                self.last_list = None;
                self.last_status = None;
            }
            Event::Control(v) => match v["t"].as_str() {
                Some("plan") => self.on_plan(&v),
                Some("stream_refused") => {
                    let ch = v["ch"].as_u64().and_then(|c| u32::try_from(c).ok()).unwrap_or(0);
                    let code = v["code"].as_str().unwrap_or("");
                    if let Some((stream, append)) = self.writer.on_refused(ch) {
                        if code == "compact" {
                            // The hub's tail is full: the refused append was not
                            // stored, so it goes, and the stream is checkpointed
                            // now; the next round sends the delta again after it.
                            tracing::info!(stream = %short(&stream), "the hub asks for a checkpoint first");
                            self.writer.store.drop_pending(&stream);
                            self.seen_sig.remove(&stream);
                            self.compact_now.insert(stream);
                            return;
                        }
                        if code == "quota" && append {
                            // The append waits; what the hub has is checkpointed.
                            self.resigned(&stream);
                            self.quota_refused(stream);
                            return;
                        }
                        let wait = match code {
                            "rate" | "unavailable" => Duration::from_millis(v["retry_ms"].as_u64().unwrap_or(1000).clamp(100, 60_000)),
                            "missing_pages" => Duration::from_secs(5),
                            "quota" => Duration::from_secs(10 * 60),
                            _ => Duration::from_secs(60 * 60),
                        };
                        if !matches!(code, "rate" | "unavailable") {
                            tracing::warn!(stream = %short(&stream), code, "the hub refused a stream write");
                            // A manifest signed again that the hub will not
                            // take: the next checkpoint signs one anyway.
                            self.resigned(&stream);
                        }
                        self.retry_at.insert(stream, Instant::now() + wait);
                    }
                }
                Some("stream_list") => {
                    // What the hub holds for this machine, asked for while
                    // streams move or are re-encrypted. Of what this agent
                    // does not know, only an older name of a stream it does
                    // know goes (a delete that never reached the hub); the
                    // rest — a store reset, a session no longer listed — may be
                    // the only copy left, and is the hub's retention sweep's
                    // to expire.
                    if self.reencrypt.is_empty() {
                        return;
                    }
                    let held: Vec<StreamId> = v["streams"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|s| s["stream"].as_str())
                        .filter_map(droppen_base::text::unhex32)
                        .map(StreamId)
                        .collect();
                    let (known, entries) = match (self.writer.store.try_all(), self.writer.store.try_index_rows()) {
                        (Ok(known), Ok(entries)) => (known, entries),
                        (Err(error), _) | (_, Err(error)) => {
                            tracing::warn!(%error, "cannot read streams.db: deleting none of the streams the hub holds");
                            return;
                        }
                    };
                    let keys: Vec<(u32, &[u8; 32])> = self.writer.keys().collect();
                    let strays = naming::strays(&held, Some(&known), Some(&entries), &keys, self.first_epoch());
                    let mine: HashSet<StreamId> = known.iter().map(|r| r.stream).collect();
                    let unknown = held.iter().filter(|s| !mine.contains(s)).count();
                    if unknown > strays.len() {
                        tracing::info!(
                            streams = unknown - strays.len(),
                            "the hub holds streams this agent cannot place; keeping them for the hub's retention sweep"
                        );
                    }
                    for stream in strays {
                        tracing::info!(stream = %short(&stream), "the hub still holds an older name of a stream that moved; deleting it");
                        self.delete_on_hub(&stream);
                    }
                }
                Some("stream_watched") => {
                    let streams: HashSet<StreamId> = v["streams"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|s| s.as_str().and_then(droppen_base::text::unhex32).map(StreamId))
                        .collect();
                    self.watch(streams);
                }
                _ => {}
            },
        }
    }

    async fn answered(&mut self, answer: Answer) {
        match answer {
            Answer::Committed { stream, checkpoint } => {
                self.retry_at.remove(&stream);
                self.compact_retry.remove(&stream);
                // Its append went in (or a rebase went past it): nothing waits
                // for `quota` any more. A compaction leaves a held one waiting —
                // at least [`QUOTA_WAIT`] from now, after the trim it makes way for.
                if self.writer.store.get(&stream).is_none_or(|r| r.pending.is_none()) {
                    self.held.remove(&stream);
                } else if let (true, Some(held)) = (checkpoint, self.held.get_mut(&stream)) {
                    held.until = held.until.max(Instant::now() + quota_wait(1, rand::random()));
                }
                // A rebuilt copy under the target epoch is acknowledged: that
                // stream is re-encrypted (and the hub dropped what was before).
                // Named per epoch, re-encryption is a move to a new name
                // instead, done when the old stream is deleted.
                if let (true, false, Some(target)) = (checkpoint, self.streams2, self.reencrypt.get(&stream).copied()) {
                    if self.writer.store.get(&stream).is_some_and(|r| r.epoch >= target) {
                        self.reencrypt.remove(&stream);
                        self.writer.store.clear_reencrypt(&stream);
                        if self.reencrypt.is_empty() {
                            tracing::info!("every stream is re-encrypted under the new machine key");
                        }
                    }
                }
                // More may be waiting behind this one (a backfill, a long index): look again soon.
                self.last_list = None;
                if let Some(row) = self.writer.store.get(&stream) {
                    if let Some(head) = self.writer.head(&row, now_ms_u64()) {
                        self.send(head);
                        self.beats.insert(stream, Instant::now());
                    }
                }
            }
            Answer::Resigned { stream } => {
                self.retry_at.remove(&stream);
                self.resigned(&stream);
                if let Some(row) = self.writer.store.get(&stream) {
                    if let Some(head) = self.writer.head(&row, now_ms_u64()) {
                        self.send(head);
                        self.beats.insert(stream, Instant::now());
                    }
                }
            }
            Answer::Conflict { stream, head } => {
                // A rebuild signs its manifest with the key in use anyway.
                self.resigned(&stream);
                tracing::info!(stream = %short(&stream), head, "the hub's stream is not where this agent left it; rebuilding it");
                self.seen_sig.remove(&stream);
                if let Err(error) = self.rebuild(&stream, head).await {
                    tracing::warn!(stream = %short(&stream), %error, "cannot rebuild a stream yet");
                    self.retry_at.insert(stream, Instant::now() + Duration::from_secs(10));
                }
            }
            Answer::Unknown => {}
        }
    }

    /// The hub said the account's plan (after sign-in, on a change, after a
    /// write refused for the quota, hourly): keep it, and the window it makes.
    fn on_plan(&mut self, v: &Value) {
        let Some(plan) = HubPlan::parse(v, now_ms_u64()) else {
            tracing::warn!("a plan message this agent cannot read; ignoring it");
            return;
        };
        let days = retention::window_days(self.env_days, Some(&plan));
        let changed = self
            .plan
            .as_ref()
            .is_none_or(|p| (p.plan.as_str(), p.retention_days, p.storage_bytes) != (plan.plan.as_str(), plan.retention_days, plan.storage_bytes));
        if self.plan.as_ref().is_none_or(|p| p.retention_days != plan.retention_days) {
            self.retention_since = now_ms_u64();
        }
        if changed || days != self.scope.days {
            tracing::info!(
                plan = %plan.plan,
                retention_days = plan.retention_days,
                storage_bytes = ?plan.storage_bytes,
                usage_bytes = plan.usage_bytes,
                window_days = days,
                "the account's plan"
            );
        }
        self.scope.days = days;
        self.writer.store.set_kv(PLAN_KEY, &serde_json::to_string(&plan).unwrap_or_default());
        self.plan = Some(plan);
        self.plan_fresh = true;
        self.freed = 0;
        // Act on it now rather than at the next tick.
        self.last_list = None;
    }

    /// Entries older than this are trimmed from session copies (none without a plan).
    pub(super) fn trim_cutoff(&self) -> Option<u64> {
        retention::trim_cutoff(self.plan.as_ref(), now_ms_u64())
    }

    /// The machine keys from `machine-keys.json` the chain committed — never
    /// one it does not (a key file left from an earlier enrollment, or one
    /// written ahead of the chain): new records are sealed under the newest
    /// of these, not the newest in the file.
    pub(super) fn load_keys(&mut self) {
        match self.files.load_machine_keys() {
            Ok(keys) => {
                for (epoch, key) in committed_only(keys, &self.committed) {
                    self.writer.add_key(epoch, key);
                }
            }
            Err(error) => tracing::warn!(%error, "cannot read the machine keys"),
        }
    }

    pub(super) fn mk(&self) -> Option<(u32, [u8; 32])> {
        self.writer.current().map(|(e, k)| (e, *k))
    }

    /// The machine-key epoch new records and pages are sealed under.
    pub(super) fn epoch(&self) -> Option<u32> {
        self.writer.current().map(|(e, _)| e)
    }

    /// The first epoch held: what every stream was named under before
    /// `streams/2`, and what a stream with no name epoch of its own still is.
    pub(super) fn first_epoch(&self) -> u32 {
        self.writer.first().map_or(0, |(e, _)| e)
    }

    /// The epoch new streams (and the index and status) are named under: the
    /// newest once a device reads epoch names, else the first.
    pub(super) fn name_target(&self) -> Option<u32> {
        if self.streams2 {
            self.epoch()
        } else {
            self.writer.first().map(|(e, _)| e)
        }
    }

    /// What a new stream named under `target` records as its name epoch.
    pub(super) fn name_for_new(&self, target: u32) -> Option<u32> {
        self.streams2.then_some(target)
    }

    /// A stream marked for re-encryption the way it was before epoch names: a
    /// rebuild in place, past its head.
    pub(super) fn legacy_reencrypt(&self, stream: &StreamId) -> bool {
        !self.streams2 && self.reencrypt.contains_key(stream)
    }

    /// The stream's row, made on first use in the current epoch.
    pub(super) fn row(&mut self, stream: StreamId, kind: Kind, source: &str, id: &str, name_epoch: Option<u32>) -> Row {
        match self.writer.store.get(&stream) {
            Some(row) => row,
            None => {
                let epoch = self.mk().map_or(0, |(e, _)| e);
                self.writer.store.create(
                    &stream,
                    NewStream {
                        kind,
                        source,
                        id,
                        epoch,
                        name_epoch,
                    },
                    now_ms_u64(),
                )
            }
        }
    }

    /// The index's or status's row under `target`'s name. One under an older
    /// name (a rotation, or the first device that reads epoch names) is marked
    /// to go once the new one is on the hub — and while it has a request in
    /// flight, the new one waits (the index's acknowledged rows are one table).
    pub(super) fn named_row(&mut self, kind: Kind, source: &str, target: u32, mk: &[u8; 32]) -> Option<Row> {
        let stream = record::stream_id(mk, source, "").ok()?;
        if let Some(row) = self.writer.store.get(&stream) {
            return Some(row);
        }
        let older: Vec<Row> = self.writer.store.all().into_iter().filter(|r| r.kind == kind).collect();
        if older.iter().any(|r| self.writer.busy(&r.stream) || r.pending.is_some()) {
            return None;
        }
        let row = self.row(stream, kind, source, "", self.name_for_new(target));
        if !older.is_empty() {
            tracing::info!(?kind, epoch = target, "naming the stream under the newest machine key");
            let streams: Vec<StreamId> = older.iter().map(|r| r.stream).collect();
            self.writer.store.mark_reencrypt(&streams, target);
            self.reencrypt = self.writer.store.reencrypt_list().into_iter().collect();
        }
        Some(row)
    }

    /// Mark every stream named before the newest epoch to move to its name:
    /// the index and status at once, the sessions from a random moment within
    /// [`naming::MIGRATE_WITHIN`] (`immediate`: now — the rotation
    /// re-encrypts, a device was removed). Kept in `streams.db`.
    pub(super) fn schedule_migration(&mut self, immediate: bool) {
        let Some(current) = self.epoch() else { return };
        let first = self.first_epoch();
        // A migration a newer epoch overtakes goes straight to the newest
        // (host identity renewal, §5.4: a removal's epoch, then the
        // renewal's): a name of an epoch in between that the hub never
        // held — nothing acknowledged, nothing written ahead — is forgotten
        // rather than filled, so nothing is moved twice.
        let never: Vec<StreamId> = self
            .writer
            .store
            .all()
            .iter()
            .filter(|r| naming::never_written(r, first, current) && !self.writer.busy(&r.stream))
            .map(|r| r.stream)
            .collect();
        for stream in never {
            tracing::info!(stream = %short(&stream), epoch = current, "a name the hub never held: skipped for the newest epoch's");
            self.forget(&stream);
        }
        let behind: Vec<StreamId> = self
            .writer
            .store
            .all()
            .iter()
            .filter(|r| naming::name_epoch(r, first) < current)
            .map(|r| r.stream)
            .collect();
        if behind.is_empty() {
            return;
        }
        self.writer.store.mark_reencrypt(&behind, current);
        self.reencrypt = self.writer.store.reencrypt_list().into_iter().collect();
        let now = now_ms_u64();
        let prior = self.writer.store.get_kv(naming::MIGRATE_AT_KEY).and_then(|v| v.parse().ok());
        let at = naming::migrate_at(now, immediate, prior, self.migrate_within, &mut rand::thread_rng());
        self.writer.store.set_kv(naming::MIGRATE_AT_KEY, &at.to_string());
        tracing::info!(
            streams = behind.len(),
            epoch = current,
            sessions_in_secs = at.saturating_sub(now) / 1000,
            "moving the streams to the newest machine key's names"
        );
    }

    pub(super) fn ready(&self, row: &Row) -> bool {
        !self.writer.busy(&row.stream) && row.pending.is_none() && !self.backing_off(&row.stream)
    }
}
