//! Per-session append/checkpoint/rebuild/re-encryption, status and heartbeats, compaction, and live draft watch.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use droppen_base::time::now_ms_u64;
use droppen_proto::frame::Frame;
use droppen_proto::record::{stream_key, StreamId, FMT_STATUS_V1};
use droppen_proto::stream::{seal_ephemeral, STATUS_SOURCE};
use droppen_proto::wire::agent::AgentToHub;
use serde_json::Value;

use super::super::hub::WireText;
use super::content::{self, CliVersions, Delta, SessionCursor};
use super::naming;
use super::plan::{cli_version, copy_start, index_plan, session_plan, session_steps, short, status_plan, SessionPlanMode, SessionPlanRequest};
use super::retention;
use super::source::{CompactionTranscript, ListedSession, Transcript};
use super::store::{Kind, Row};
use super::writer::{Plan, Step};
use super::{
    compaction, CompactFailure, Sync, DRAFT_EVERY, GONE_RETRY, HEARTBEAT_EVERY, MAX_COMPACT_FAILURES_PER_ROUND, MAX_IN_FLIGHT, PAGES_OVER,
    REBUILD_OVER, REENCRYPT_RETRY,
};

impl Sync {
    /// Bring a session's copy up to its transcript; `as_pages`: a first upload goes up as pages whatever its size.
    pub(super) async fn session_round(&mut self, row: &Row, summary: &dyn ListedSession, sig: &str, as_pages: bool) -> Result<(), String> {
        let fresh = row.next_seq == 0 && row.manifest_upto.is_none() && row.cursor.is_empty();
        let transcript: Arc<dyn Transcript> = if fresh {
            summary.read_transcript().await.ok_or("unreadable")?
        } else {
            summary.transcript(sig).await.ok_or("unreadable")?
        };
        let chain = transcript.chain();
        let len = transcript.len();
        if self.legacy_reencrypt(&row.stream) && !fresh {
            // Past the head, so the hub drops every older record at once.
            return self.rebuild_session(row, &*transcript, sig, row.next_seq + 1, true);
        }
        if fresh {
            let cutoff = self.trim_cutoff();
            let (start, windowed) = copy_start(transcript.items(), cutoff);
            let size: usize = (start..len).map(|i| transcript.items().size(i)).sum();
            if size > PAGES_OVER || windowed || as_pages {
                // A long history goes up as pages: one upload, no records to
                // compact later — and so does one the retention window trims,
                // so its window-start page comes first. Its link is fresh, not
                // the empty stream's: a reader that subscribed before the
                // stream existed holds the empty state at seq 0 and must not
                // take this for a compaction it is already consistent with.
                let (plan, _) = session_plan(
                    row,
                    &*transcript,
                    SessionPlanRequest {
                        sig,
                        start,
                        upto: 0,
                        mode: SessionPlanMode::Rebase,
                        cutoff,
                        epoch: self.epoch(),
                    },
                );
                self.checkpoint(row, plan)?;
            } else {
                let steps = session_steps(&*transcript, start, start, len, chain, sig);
                if !self.append(row, &steps) {
                    return Ok(());
                }
            }
            self.seen_sig.insert(row.stream, sig.to_string());
            return Ok(());
        }
        let cursor = SessionCursor::parse(&row.cursor).unwrap_or_default();
        match cursor.delta(chain) {
            Delta::None => {}
            Delta::From(from) if from >= cursor.start => {
                let bytes: usize = (from..len).map(|i| transcript.items().size(i)).sum();
                if bytes > REBUILD_OVER {
                    return self.rebuild_session(row, &*transcript, sig, row.next_seq, true);
                }
                let steps = session_steps(&*transcript, cursor.start, from, len, chain, sig);
                if !self.append(row, &steps) {
                    // More than one `APPEND` holds: the rest goes at the next
                    // round after this one's `ACK`, though the transcript has
                    // not changed since — not only once it does.
                    return Ok(());
                }
            }
            Delta::From(_) | Delta::Rebuild => {
                tracing::info!(stream = %short(&row.stream), "a transcript changed under its copy; rebuilding it");
                return self.rebuild_session(row, &*transcript, sig, row.next_seq, true);
            }
        }
        self.seen_sig.insert(row.stream, sig.to_string());
        Ok(())
    }

    /// Send what of `steps` fits one `APPEND` ([`super::writer::Writer::append`]):
    /// `false` when some are left for a later round. Nothing sent (a
    /// request in flight, an error) is `true`: that waits for a change.
    pub(super) fn append(&mut self, row: &Row, steps: &[Step]) -> bool {
        match self.writer.append(row, steps) {
            Ok(Some(frame)) => {
                let mut all = true;
                if let Frame::Append { records, .. } = &frame {
                    self.budget.spend(records.iter().map(|r| r.ct.len()).sum());
                    all = records.len() >= steps.len();
                }
                self.send(frame);
                all
            }
            Ok(None) => true,
            Err(error) => {
                tracing::warn!(stream = %short(&row.stream), %error, "cannot seal an append");
                true
            }
        }
    }

    pub(super) fn checkpoint(&mut self, row: &Row, plan: Plan) -> Result<(), String> {
        let frames = self.writer.checkpoint(row, plan, now_ms_u64())?;
        for frame in frames {
            if let Frame::Page { data, .. } = &frame {
                self.budget.spend(data.len());
            }
            self.send(frame);
        }
        self.writer.store.touch_checkpoint(&row.stream, now_ms_u64());
        Ok(())
    }

    pub(super) fn rebuild_session(&mut self, row: &Row, transcript: &dyn Transcript, sig: &str, upto: u64, fresh_link: bool) -> Result<(), String> {
        let start = content::session_start(transcript.len());
        let mode = if fresh_link {
            SessionPlanMode::Rebase
        } else {
            SessionPlanMode::CompactNoReuse
        };
        let (plan, _) = session_plan(
            row,
            transcript,
            SessionPlanRequest {
                sig,
                start,
                upto,
                mode,
                cutoff: self.trim_cutoff(),
                epoch: self.epoch(),
            },
        );
        self.checkpoint(row, plan)?;
        self.seen_sig.insert(row.stream, sig.to_string());
        Ok(())
    }

    /// Rebuild `stream` from this machine's truth, past the hub's `head`.
    pub(super) async fn rebuild(&mut self, stream: &StreamId, head: u64) -> Result<(), String> {
        let row = self.writer.store.get(stream).ok_or("no such stream")?;
        let upto = head.max(row.next_seq);
        match row.kind {
            Kind::Index => {
                let held_out: HashSet<String> = self.writer.store.evicted().into_keys().collect();
                let target = self.name_target().ok_or("no machine key")?;
                let rows = self.index_entries(&self.list().await, &held_out, target, now_ms_u64());
                let plan = index_plan(&rows, upto, true);
                self.checkpoint(&row, plan)
            }
            Kind::Status => {
                let body = self.status_body().await;
                let plan = status_plan(&body, upto, true);
                self.checkpoint(&row, plan)
            }
            Kind::Session => {
                let source = self.source_of(&row).ok_or("an unknown session stream")?;
                let (transcript, sig) = match self.source.transcript_for_compaction(source, &row.id).await {
                    CompactionTranscript::Ready { transcript, sig, .. } => (transcript, sig),
                    CompactionTranscript::Missing => return Err("the session is gone".into()),
                    CompactionTranscript::Unreadable => return Err("unreadable".into()),
                };
                self.rebuild_session(&row, &*transcript, &sig, upto, true)
            }
        }
    }

    /// Rebuild `row` under the newest machine key, past its head, so the hub
    /// deletes every record (and page) sealed under the keys before it. A
    /// session no longer in the list is not deleted for it — the list may be
    /// short — but kept, marked, and tried again later; the window round
    /// deletes its copy once that has not been written for the whole window.
    /// Any other failure is tried again after [`REENCRYPT_RETRY`]: a session
    /// whose transcript stays unreadable is not parsed again every round.
    pub(super) async fn reencrypt_stream(&mut self, row: &Row) -> Result<(), String> {
        let result = self.rebuild(&row.stream, row.next_seq + 1).await;
        if let Err(error) = &result {
            if error.contains("the session is gone") {
                tracing::info!(stream = %short(&row.stream), "a session not in the list: keeping its copy, to re-encrypt once it is back");
                self.retry_at.insert(row.stream, Instant::now() + GONE_RETRY);
            } else {
                tracing::warn!(stream = %short(&row.stream), %error, "cannot re-encrypt a stream yet");
                self.retry_at.insert(row.stream, Instant::now() + REENCRYPT_RETRY);
            }
        }
        result
    }

    /// Re-encrypt whatever is still marked, in scope or not (the list round
    /// only visits recent sessions): a session `listed` (`source/id`) this
    /// round names; one it does not name is kept ([`naming::reencrypt_fate`]).
    pub(super) async fn reencrypt_round(&mut self, listed: &HashSet<String>) {
        let all = match self.writer.store.try_all() {
            Ok(all) => all,
            Err(error) => {
                tracing::warn!(%error, "cannot read streams.db: nothing is re-encrypted this round");
                return;
            }
        };
        let marked: Vec<StreamId> = self.reencrypt.keys().copied().collect();
        for stream in marked {
            if self.writer.in_flight() >= MAX_IN_FLIGHT || !self.budget.available() {
                break;
            }
            let Some(row) = all.iter().find(|r| r.stream == stream) else {
                self.reencrypt.remove(&stream);
                self.writer.store.clear_reencrypt(&stream);
                continue;
            };
            if self.ready(row) && naming::reencrypt_fate(row, listed) == naming::Fate::Rebuild {
                let _ = self.reencrypt_stream(row).await;
            }
        }
    }

    pub(super) fn ask_stream_list(&self) {
        if let Some(text) = &self.text {
            let _ = text.send(AgentToHub::StreamList.text());
        }
    }

    /// Ask the hub to delete `stream` (this machine's own), and forget it —
    /// so a session back in scope later is copied again from nothing.
    pub(super) fn delete_on_hub(&mut self, stream: &StreamId) {
        if let Some(text) = &self.text {
            let delete = AgentToHub::StreamDelete {
                stream: droppen_base::text::hex(&stream.0),
            };
            let _ = text.send(delete.text());
        }
        self.forget(stream);
    }

    /// Forget `stream` here (what [`Sync::delete_on_hub`] does after telling the hub).
    pub(super) fn forget(&mut self, stream: &StreamId) {
        self.reencrypt.remove(stream);
        self.resigned(stream);
        self.seen_sig.remove(stream);
        self.retry_at.remove(stream);
        self.compact_now.remove(stream);
        self.held.remove(stream);
        self.compact_retry.remove(stream);
        self.beats.remove(stream);
        if let Some(task) = self.drafts.remove(stream) {
            task.abort();
        }
        self.writer.store.forget(stream);
    }

    // ------------------------------------------------------------ status

    async fn status_body(&mut self) -> Vec<u8> {
        let settings = self.loopback.get_json("/api/settings").await;
        let accounts = self.loopback.get_json("/api/accounts").await;
        let quota = self.loopback.get_json("/api/stats/quota").await;
        let cli = self.cli_versions().await;
        let name = self
            .display_name
            .clone()
            .or_else(|| settings.as_ref().and_then(|s| s["hostname"].as_str()).map(str::to_string));
        // The machine key epoch it writes under: a device compares it with the
        // chain's newest and hands the key over again if this machine lags.
        let mk_epoch = self.mk().map(|(e, _)| e);
        let controllers = (self.controllers)();
        content::StatusBody::new(now_ms_u64(), name, mk_epoch, settings, accounts.as_ref(), quota, cli)
            .with_system(crate::system::os(), droppen_http::SERVER_VERSION)
            .with_alarms(&self.alarms)
            .with_changes(&self.changes)
            .with_controllers(controllers.as_ref())
            .encode()
    }

    async fn cli_versions(&mut self) -> Option<CliVersions> {
        if let Some((at, v)) = &self.cli {
            if at.elapsed() < Duration::from_secs(60 * 60) {
                return v.clone();
            }
        }
        let v = if droppen_base::env::var("DROPPEN_AGENT_STATUS_CLI").as_deref() == Some("0") {
            None
        } else {
            Some(CliVersions {
                claude: cli_version("claude").await,
                codex: cli_version("codex").await,
            })
        };
        self.cli = Some((Instant::now(), v.clone()));
        v
    }

    pub(super) async fn status_round(&mut self) {
        let Some(target) = self.name_target() else { return };
        let Some(mk) = self.writer.key(target).copied() else { return };
        // Under the newest name it may have; an old one goes once this is on the hub.
        let Some(row) = self.named_row(Kind::Status, STATUS_SOURCE, target, &mk) else {
            self.last_status = None;
            return;
        };
        if !self.ready(&row) {
            return;
        }
        if self.legacy_reencrypt(&row.stream) {
            let _ = self.reencrypt_stream(&row).await;
            return;
        }
        let body = self.status_body().await;
        // Unchanged: nothing to write — unless a day went by without a write,
        // which the hub would take for a machine gone (it expires streams by
        // their last content write).
        if !row.cursor.is_empty()
            && content::status_fingerprint(row.cursor.as_bytes()) == content::status_fingerprint(&body)
            && !retention::refresh_due(row.updated_ms, now_ms_u64())
        {
            return;
        }
        let cursor = String::from_utf8(body.clone()).unwrap_or_default();
        self.append(
            &row,
            &[Step {
                fmt: FMT_STATUS_V1,
                body,
                cursor,
                diff: None,
            }],
        );
    }

    // ------------------------------------------------------------ upkeep

    pub(super) fn heartbeats(&mut self) {
        let now = Instant::now();
        let mut sent = 0;
        for row in self.writer.store.all() {
            if sent >= 20 {
                break;
            }
            if row.next_seq == 0 && row.manifest_upto.is_none() {
                continue;
            }
            if self.beats.get(&row.stream).is_some_and(|t| now.duration_since(*t) < HEARTBEAT_EVERY) || !self.ready(&row) {
                continue;
            }
            if let Some(head) = self.writer.head(&row, now_ms_u64()) {
                self.send(head);
                self.beats.insert(row.stream, now);
                sent += 1;
            }
        }
    }

    pub(super) async fn compactions(&mut self) {
        // Once the account's storage quota is no longer full, immediately
        // unblock routine archived rebases that were deferred for storage
        // without touching real missing-file or transient back-offs.
        if !self.storage_full() {
            self.compact_retry.retain(|_, r| !r.deferred_for_storage);
        }
        if self.writer.in_flight() >= MAX_IN_FLIGHT || (!self.budget.available() && self.compact_now.is_empty()) {
            return;
        }
        let now = now_ms_u64();
        let when = compaction();
        let cutoff = self.trim_cutoff();
        let mut candidates: Vec<(bool, Row)> = self
            .writer
            .store
            .all()
            .into_iter()
            .filter_map(|row| {
                // An index under an old name takes no more appends and goes soon;
                // checkpointing it would rewrite the acknowledged rows, which are
                // the new one's now.
                let retiring = self.streams2 && row.kind == Kind::Index && self.reencrypt.contains_key(&row.stream);
                let asked = self.compact_now.contains(&row.stream);
                // One whose append waits for `quota`: once per refusal, so a
                // checkpoint that fails too (its pages over the storage quota)
                // is not tried again before the append is.
                let open = self.ready(&row) || (asked && self.may_compact_held(&row));
                let due = when.due(&row, now, asked) || retention::trim_due(&row, cutoff, self.retention_since, now);
                (open && !retiring && due && !self.compact_backing_off(&row.stream, asked)).then_some((asked, row))
            })
            .collect();
        // Priority: explicit requests (`compact_now`: hub `compact` / `quota`)
        // strictly first; then healthy peers ahead of streams with prior
        // failure history whose back-off just expired (so an expiring failure
        // wave never blocks healthy peers); then streams with an uncovered
        // Redis tail ahead of page-trim-only checkpoints; then fair rotation
        // by oldest `checkpoint_ms` (`None` first), breaking ties by largest
        // `tail_bytes` so big tails drain quickly without starving smaller ones.
        candidates.sort_by_key(|(asked, row)| {
            (
                !*asked,
                self.compact_retry.contains_key(&row.stream),
                row.tail_bytes == 0,
                row.checkpoint_ms.unwrap_or(0),
                std::cmp::Reverse(row.tail_bytes),
                row.stream.0,
            )
        });
        let mut sent = 0usize;
        let mut failures = 0usize;
        for (asked, row) in candidates {
            if self.writer.in_flight() >= MAX_IN_FLIGHT {
                break;
            }
            if (sent > 0 || !asked) && !self.budget.available() {
                break;
            }
            self.compact_now.remove(&row.stream);
            let result = match row.kind {
                Kind::Index => {
                    let rows = self.writer.store.index_rows();
                    self.checkpoint(&row, index_plan(&rows, row.next_seq, false))
                        .map_err(CompactFailure::Transient)
                }
                Kind::Status => self
                    .checkpoint(&row, status_plan(row.cursor.as_bytes(), row.next_seq, false))
                    .map_err(CompactFailure::Transient),
                Kind::Session => self.compact_session(&row, asked).await,
            };
            match result {
                Ok(()) => {
                    self.compact_retry.remove(&row.stream);
                    sent += 1;
                }
                Err(failure) => {
                    self.note_compact_failure(row.stream, failure);
                    failures += 1;
                    if failures >= MAX_COMPACT_FAILURES_PER_ROUND {
                        break;
                    }
                }
            }
        }
    }

    async fn compact_session(&mut self, row: &Row, asked: bool) -> Result<(), CompactFailure> {
        let source = self
            .source_of(row)
            .ok_or_else(|| CompactFailure::Missing("an unknown session stream".into()))?;
        let (transcript, sig, archived) = match self.source.transcript_for_compaction(source, &row.id).await {
            CompactionTranscript::Ready { transcript, sig, archived } => (transcript, sig, archived),
            CompactionTranscript::Missing => return Err(CompactFailure::Missing("the session is gone".into())),
            CompactionTranscript::Unreadable => return Err(CompactFailure::Transient("unreadable".into())),
        };
        let cursor = SessionCursor::parse(&row.cursor);
        // The pages must be exactly what the records fold to: the transcript
        // still agrees with the copy through its end, and the pages stop there.
        let chain = transcript.chain();
        let matched = cursor
            .as_ref()
            .is_some_and(|cursor| cursor.end_fp().is_some_and(|fp| chain.at(cursor.end).is_some_and(|ours| ours == fp)));
        if !matched {
            if archived && (row.pending.is_none() || self.held.contains_key(&row.stream)) {
                // Archived rebases re-upload all pages from scratch (`reuse = false`).
                // Skip routine (`!asked`) rebases while the account's plan storage
                // quota is full (`storage_full()`), which is distinct from the
                // hub's per-account Redis tail cap so tail-cap recovery is never
                // blocked when storage still has room.
                if !asked && self.storage_full() {
                    return Err(CompactFailure::StorageFull);
                }
                // Archived sessions are excluded from `list_round` and moving a
                // transcript into an archive directory changes its path-seeded
                // fingerprint chain. Rebuild at `row.next_seq` with a fresh link
                // so the hub can trim the tail and (for a held append) clear the
                // superseded pending write atomically on ACK.
                return self
                    .rebuild_session(row, &*transcript, &sig, row.next_seq, true)
                    .map_err(CompactFailure::Transient);
            }
            if !archived {
                self.seen_sig.remove(&row.stream);
            }
            let reason = if cursor.is_none() {
                "no cursor"
            } else {
                "the transcript moved on; the next delta first"
            };
            return Err(CompactFailure::Transient(reason.into()));
        }
        let cursor = cursor.expect("matched implies Some(cursor)");
        let truncated = transcript.prefix(cursor.end);
        let (mut plan, base) = session_plan(
            row,
            &*truncated,
            SessionPlanRequest {
                sig: &cursor.sig,
                start: cursor.start,
                upto: row.next_seq,
                mode: SessionPlanMode::Compact,
                cutoff: self.trim_cutoff(),
                epoch: self.epoch(),
            },
        );
        // The same cursor, but for where the copy now starts (the retention
        // window may have moved it on).
        plan.cursor = SessionCursor { start: base, ..cursor }.encode();
        self.checkpoint(row, plan).map_err(CompactFailure::Transient)
    }

    // ------------------------------------------------------------ drafts

    pub(super) fn watch(&mut self, streams: HashSet<StreamId>) {
        for gone in self.watched.difference(&streams).copied().collect::<Vec<_>>() {
            if let Some(task) = self.drafts.remove(&gone) {
                task.abort();
            }
        }
        self.watched = streams;
        let Some((epoch, mk)) = self.mk() else { return };
        let Some(out) = self.out.clone() else { return };
        for stream in self.watched.clone() {
            if self.drafts.contains_key(&stream) {
                continue;
            }
            let Some((source, id)) = self.names.get(&stream).cloned() else {
                continue;
            };
            if self.writer.store.get(&stream).is_none() {
                continue;
            }
            let Some(mut rx) = self.source.drafts(&source, &id) else {
                continue;
            };
            let key = stream_key(&mk, &stream);
            let signing = self.writer.signing().clone();
            let out = out.clone();
            self.drafts.insert(
                stream,
                tokio::spawn(async move {
                    let mut last_v = u64::MAX;
                    while rx.changed().await {
                        tokio::time::sleep(DRAFT_EVERY).await;
                        let draft = rx.seen();
                        if draft.v == last_v {
                            continue;
                        }
                        last_v = draft.v;
                        let mut body = draft.body;
                        body["type"] = Value::String("draft".into());
                        let Ok(bytes) = serde_json::to_vec(&body) else { continue };
                        if bytes.len() > content::BODY_BUDGET {
                            continue;
                        }
                        let Ok(payload) = seal_ephemeral(&key, &stream, epoch, &bytes, &signing, &mut rand::rngs::OsRng) else {
                            continue;
                        };
                        if out.send(Frame::Ephemeral { ch: 0, stream, payload }).is_err() {
                            break;
                        }
                    }
                }),
            );
        }
    }
}
