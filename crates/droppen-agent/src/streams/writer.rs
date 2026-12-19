//! The agent's side of its streams, sans IO: seal what the sync task decides
//! to write, keep at most one request per stream in flight, and fold the
//! hub's answers into [`super::store`] — always the position and the cursor
//! together, in one transaction, when the `ACK` is handled.
//!
//! - **Append**: the records are written ahead ([`Store::write_ahead`]) and
//!   then sent as `APPEND {ch: request, expect_seq}`. An `ACK` commits them;
//!   a `CONFLICT` means the hub's stream is not where this agent thought it
//!   was (it lost records, or holds ones this agent forgot), and the sync task
//!   rebuilds the stream from the machine's own truth with a rebase. After a
//!   reconnect the written-ahead bytes are sent again as they were, which the
//!   hub acknowledges whether or not it had committed them.
//! - **Checkpoint**: new pages go up as `PAGE` frames, then `CHECKPOINT` with
//!   a manifest signed over a head at `upto` — this agent's own position for a
//!   compaction (same link: readers holding the records carry on), or a fresh
//!   link for a rebase. Its `ACK` commits the new position, cursor and page
//!   list together.
//! - **Heads**: one after every acknowledged append, and as heartbeats.

use std::collections::{BTreeMap, HashMap};

use ed25519_dalek::SigningKey;
use rand::rngs::OsRng;
use rand::RngCore;
use droppen_proto::frame::{Frame, MAX_PAYLOAD_LEN};
use droppen_proto::record::{stream_key, Compression, LogWriter, SealedRecord, StreamId};
use droppen_proto::stream::{seal_page, Manifest};
use zeroize::Zeroizing;

use super::store::{Checkpoint, IndexDiff, PageRef, Pending, Row, Store};

/// What the records of one `APPEND` may add up to.
const APPEND_BUDGET: usize = MAX_PAYLOAD_LEN - 32 - 8 - 2;

/// One body to append, with the cursor the stream stands at once it is in.
#[derive(Debug, Clone)]
pub(crate) struct Step {
    pub fmt: u16,
    pub body: Vec<u8>,
    pub cursor: String,
    /// Index streams: the rows this body changes.
    pub diff: Option<IndexDiff>,
}

/// A page of a checkpoint: a page the last manifest already named, or a new body.
#[derive(Debug, Clone)]
pub(crate) enum PageSpec {
    Reuse(PageRef),
    New {
        body: Vec<u8>,
        from: usize,
        to: usize,
        fp: String,
        /// The newest dated entry it holds (session pages).
        last_ms: Option<u64>,
        /// A session copy's window-start page ([`super::content::window_body`]).
        window: bool,
    },
}

impl PageSpec {
    /// A page that is only a body (index, status).
    pub(crate) fn body(body: Vec<u8>) -> Self {
        PageSpec::New {
            body,
            from: 0,
            to: 0,
            fp: String::new(),
            last_ms: None,
            window: false,
        }
    }
}

/// A checkpoint to write.
#[derive(Debug, Clone)]
pub(crate) struct Plan {
    pub fmt: u16,
    pub pages: Vec<PageSpec>,
    /// Where the manifest stands: this agent's position (compaction), or past
    /// the hub's head (rebase).
    pub upto: u64,
    /// `None`: keep the stream's link (compaction); `Some`: a fresh one (rebase).
    pub fresh_link: bool,
    pub cursor: String,
    pub state_bytes: i64,
    /// Index streams: the rows the pages hold.
    pub rows: Option<Vec<(String, String)>>,
}

enum InFlight {
    Append {
        stream: StreamId,
    },
    Checkpoint {
        stream: StreamId,
        epoch: u32,
        next_seq: u64,
        link: [u8; 32],
        cursor: String,
        pages: Vec<PageRef>,
        state_bytes: i64,
        rows: Option<Vec<(String, String)>>,
    },
    /// The stream's manifest as it stands, signed again ([`Writer::resign`]).
    Resign {
        stream: StreamId,
    },
}

/// What an answer from the hub came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Answer {
    /// An append or a checkpoint is committed; the head frame to send follows.
    Committed { stream: StreamId, checkpoint: bool },
    /// A re-signed manifest is committed: nothing of the stream moved.
    Resigned { stream: StreamId },
    /// The hub's stream is elsewhere (`head`): rebuild it.
    Conflict { stream: StreamId, head: u64 },
    /// Not ours (an old request from a connection that has gone).
    Unknown,
}

pub(crate) struct Writer {
    pub store: Store,
    keys: BTreeMap<u32, Zeroizing<[u8; 32]>>,
    signing: SigningKey,
    inflight: HashMap<u32, InFlight>,
    busy: HashMap<StreamId, u32>,
    next_req: u32,
}

impl Writer {
    pub(crate) fn new(store: Store, signing: SigningKey) -> Self {
        Self {
            store,
            keys: BTreeMap::new(),
            signing,
            inflight: HashMap::new(),
            busy: HashMap::new(),
            next_req: 1,
        }
    }

    /// Learn machine key `epoch`.
    pub(crate) fn add_key(&mut self, epoch: u32, mk: Zeroizing<[u8; 32]>) {
        self.keys.insert(epoch, mk);
    }

    /// The newest epoch held, and its key.
    pub(crate) fn current(&self) -> Option<(u32, &[u8; 32])> {
        self.keys.iter().next_back().map(|(e, k)| (*e, &**k))
    }

    /// The first epoch held, and its key: what every stream was named under
    /// before `streams/2` (relay-and-plans §5), and what a stream with no
    /// name epoch of its own still is.
    pub(crate) fn first(&self) -> Option<(u32, &[u8; 32])> {
        self.keys.iter().next().map(|(e, k)| (*e, &**k))
    }

    /// The machine's signing key (heads, manifests, drafts).
    pub(crate) fn signing(&self) -> &SigningKey {
        &self.signing
    }

    pub(crate) fn key(&self, epoch: u32) -> Option<&[u8; 32]> {
        self.keys.get(&epoch).map(|k| &**k)
    }

    /// Every machine key held, oldest first.
    pub(crate) fn keys(&self) -> impl Iterator<Item = (u32, &[u8; 32])> {
        self.keys.iter().map(|(e, k)| (*e, &**k))
    }

    /// Whether a request for `stream` is in flight.
    pub(crate) fn busy(&self, stream: &StreamId) -> bool {
        self.busy.contains_key(stream)
    }

    pub(crate) fn in_flight(&self) -> usize {
        self.inflight.len()
    }

    /// The connection went: nothing in flight will be answered.
    pub(crate) fn disconnected(&mut self) {
        self.inflight.clear();
        self.busy.clear();
    }

    fn request(&mut self, stream: StreamId, what: InFlight) -> u32 {
        let ch = self.next_req;
        self.next_req = self.next_req.wrapping_add(1).max(1);
        self.inflight.insert(ch, what);
        self.busy.insert(stream, ch);
        ch
    }

    /// A writer that seals new records in the newest epoch, carrying on from
    /// `row`'s position: a new machine key changes which key the next record
    /// is sealed under, never the chain it extends.
    fn writer(&self, row: &Row) -> Option<LogWriter> {
        let (epoch, mk) = self.current()?;
        Some(LogWriter::new(mk, epoch, row.stream, row.next_seq, row.link))
    }

    /// Seal as many of `steps` as fit one `APPEND`, write them ahead, and
    /// return the frame — or `None` when nothing could be sealed. The rest
    /// waits for the next round, after this one's `ACK`.
    pub(crate) fn append(&mut self, row: &Row, steps: &[Step]) -> Result<Option<Frame>, String> {
        if self.busy(&row.stream) || row.pending.is_some() || steps.is_empty() {
            return Ok(None);
        }
        let mut w = self.writer(row).ok_or_else(|| format!("no machine key for epoch {}", row.epoch))?;
        let mut records: Vec<SealedRecord> = Vec::new();
        let mut size = 0;
        let mut cursor = String::new();
        let mut diff = IndexDiff::default();
        let mut has_diff = false;
        for step in steps {
            let mut probe = w.clone();
            let sealed = probe
                .append(step.fmt, &step.body, Compression::None, &mut OsRng)
                .map_err(|e| e.to_string())?;
            let len = sealed.ct.len() + 28;
            if !records.is_empty() && size + len > APPEND_BUDGET {
                break;
            }
            size += len;
            w = probe;
            records.push(sealed);
            cursor = step.cursor.clone();
            if let Some(d) = &step.diff {
                has_diff = true;
                diff.removed.retain(|k| !d.upserts.iter().any(|(u, _)| u == k));
                diff.upserts
                    .retain(|(k, _)| !d.removed.contains(k) && !d.upserts.iter().any(|(u, _)| u == k));
                diff.removed.extend(d.removed.iter().cloned());
                diff.upserts.extend(d.upserts.iter().cloned());
            }
        }
        let pending = Pending {
            expect_seq: row.next_seq,
            bytes: records.iter().map(|r| r.ct.len() as i64).sum(),
            records,
            next_seq: w.next_seq(),
            link: w.link(),
            cursor,
            diff: has_diff.then(|| serde_json::to_string(&diff).unwrap_or_default()),
        };
        self.store.write_ahead(&row.stream, &pending).map_err(|e| e.to_string())?;
        let ch = self.request(row.stream, InFlight::Append { stream: row.stream });
        Ok(Some(Frame::Append {
            ch,
            stream: row.stream,
            expect_seq: pending.expect_seq,
            records: pending.records,
        }))
    }

    /// Send a written-ahead append again, byte for byte.
    pub(crate) fn resend(&mut self, row: &Row) -> Option<Frame> {
        let pending = row.pending.as_ref()?;
        if self.busy(&row.stream) {
            return None;
        }
        let ch = self.request(row.stream, InFlight::Append { stream: row.stream });
        Some(Frame::Append {
            ch,
            stream: row.stream,
            expect_seq: pending.expect_seq,
            records: pending.records.clone(),
        })
    }

    /// A signed head at `row`'s position, in the epoch of its last record.
    pub(crate) fn head(&self, row: &Row, now_ms: u64) -> Option<Frame> {
        let mk = self.key(row.epoch).or_else(|| self.current().map(|(_, k)| k))?;
        let w = LogWriter::new(mk, row.epoch, row.stream, row.next_seq, row.link);
        Some(Frame::Head {
            ch: 0,
            head: w.head(&self.signing, now_ms).encode(),
        })
    }

    /// The `PAGE` frames and the `CHECKPOINT` for `plan`, in the current epoch.
    pub(crate) fn checkpoint(&mut self, row: &Row, plan: Plan, now_ms: u64) -> Result<Vec<Frame>, String> {
        if self.busy(&row.stream) {
            return Ok(Vec::new());
        }
        let (epoch, mk) = self.current().ok_or("no machine key")?;
        let mk = *mk;
        let key = stream_key(&mk, &row.stream);
        let mut frames = Vec::new();
        let mut refs = Vec::with_capacity(plan.pages.len());
        for spec in plan.pages {
            match spec {
                // A page sealed in another epoch is not reused in this one.
                PageSpec::Reuse(r) if r.epoch == epoch => refs.push(r),
                PageSpec::Reuse(_) => return Err("a reused page from another epoch".into()),
                PageSpec::New {
                    body,
                    from,
                    to,
                    fp,
                    last_ms,
                    window,
                } => {
                    let page = seal_page(&key, &row.stream, epoch, plan.fmt, &body, Compression::None, &mut OsRng).map_err(|e| e.to_string())?;
                    let data = page.encode();
                    let hash = droppen_proto::stream::page_hash(&data);
                    let size = data.len() as u64;
                    frames.push(Frame::Page {
                        ch: 0,
                        stream: row.stream,
                        hash,
                        data,
                    });
                    refs.push(PageRef {
                        hash: droppen_base::text::hex(&hash),
                        from,
                        to,
                        fp,
                        epoch,
                        window,
                        last_ms,
                        size,
                    });
                }
            }
        }
        let link = if plan.fresh_link {
            let mut l = [0u8; 32];
            OsRng.fill_bytes(&mut l);
            l
        } else {
            row.link
        };
        let head = LogWriter::new(&mk, epoch, row.stream, plan.upto, link).head(&self.signing, now_ms);
        let hashes = refs
            .iter()
            .map(|r| droppen_base::text::unhex32(&r.hash).ok_or("a bad page hash"))
            .collect::<Result<Vec<_>, _>>()?;
        let manifest = Manifest::sign(head, hashes, &self.signing).map_err(|e| e.to_string())?;
        let ch = self.request(
            row.stream,
            InFlight::Checkpoint {
                stream: row.stream,
                epoch,
                next_seq: plan.upto,
                link,
                cursor: plan.cursor,
                pages: refs,
                state_bytes: plan.state_bytes,
                rows: plan.rows,
            },
        );
        frames.push(Frame::Checkpoint {
            ch,
            stream: row.stream,
            upto_seq: plan.upto,
            manifest: manifest.encode(),
        });
        Ok(frames)
    }

    /// A `CHECKPOINT` that signs `row`'s manifest again under this writer's
    /// key — the same position, link and pages, only the signatures new — for
    /// a stream whose manifest stands at its position (no record after it).
    /// After an identity renewal (`docs/host-identity-rotation.md` §5.4)
    /// readers take a manifest from the hub only under the machine's current
    /// key; this keeps a copy nothing rewrites (outside the sync window,
    /// waiting for retention) readable. `None` when there is nothing to sign
    /// so, or a request for it is in flight.
    pub(crate) fn resign(&mut self, row: &Row, now_ms: u64) -> Option<Frame> {
        if self.busy(&row.stream) || row.manifest_upto != Some(row.next_seq) {
            return None;
        }
        let mk = self.key(row.epoch).or_else(|| self.current().map(|(_, k)| k))?;
        let head = LogWriter::new(mk, row.epoch, row.stream, row.next_seq, row.link).head(&self.signing, now_ms);
        let hashes = row
            .pages
            .iter()
            .map(|r| droppen_base::text::unhex32(&r.hash))
            .collect::<Option<Vec<_>>>()?;
        let manifest = Manifest::sign(head, hashes, &self.signing).ok()?;
        let ch = self.request(row.stream, InFlight::Resign { stream: row.stream });
        Some(Frame::Checkpoint {
            ch,
            stream: row.stream,
            upto_seq: row.next_seq,
            manifest: manifest.encode(),
        })
    }

    /// `ACK {ch, head}`.
    pub(crate) fn on_ack(&mut self, ch: u32, head: u64, now_ms: u64) -> Answer {
        let Some(what) = self.inflight.remove(&ch) else { return Answer::Unknown };
        match what {
            InFlight::Resign { stream } => {
                self.busy.remove(&stream);
                Answer::Resigned { stream }
            }
            InFlight::Append { stream } => {
                self.busy.remove(&stream);
                let Some(row) = self.store.get(&stream) else { return Answer::Unknown };
                match row.pending {
                    Some(p) if p.next_seq == head => {
                        if let Err(error) = self.store.commit_pending(&stream, now_ms) {
                            tracing::error!(%error, "cannot record an acknowledged append; it will be re-sent");
                            return Answer::Unknown;
                        }
                        Answer::Committed { stream, checkpoint: false }
                    }
                    // Acknowledged at a position we did not ask for: the hub is elsewhere.
                    _ => {
                        self.store.drop_pending(&stream);
                        Answer::Conflict { stream, head }
                    }
                }
            }
            InFlight::Checkpoint {
                stream,
                epoch,
                next_seq,
                link,
                cursor,
                pages,
                state_bytes,
                rows,
            } => {
                self.busy.remove(&stream);
                // A rebase stands where it said; a compaction leaves the head
                // where the stream's records are, which is ours.
                let _ = head;
                if let Err(error) = self.store.commit_checkpoint(
                    &stream,
                    Checkpoint {
                        epoch,
                        next_seq,
                        link: &link,
                        cursor: &cursor,
                        pages: &pages,
                        state_bytes,
                        rows: rows.as_deref(),
                    },
                    now_ms,
                ) {
                    tracing::error!(%error, "cannot record an acknowledged checkpoint");
                    return Answer::Unknown;
                }
                Answer::Committed { stream, checkpoint: true }
            }
        }
    }

    /// `CONFLICT {ch, head}`.
    pub(crate) fn on_conflict(&mut self, ch: u32, head: u64) -> Answer {
        let Some(what) = self.inflight.remove(&ch) else { return Answer::Unknown };
        let stream = match what {
            InFlight::Append { stream } => {
                self.store.drop_pending(&stream);
                stream
            }
            InFlight::Checkpoint { stream, .. } | InFlight::Resign { stream } => stream,
        };
        self.busy.remove(&stream);
        Answer::Conflict { stream, head }
    }

    /// A `stream_refused` for request `ch`: the stream it was for (its
    /// written-ahead append stays, to be re-sent after the back-off), and
    /// whether the request was that append.
    pub(crate) fn on_refused(&mut self, ch: u32) -> Option<(StreamId, bool)> {
        let what = self.inflight.remove(&ch)?;
        let (stream, append) = match what {
            InFlight::Append { stream } => (stream, true),
            InFlight::Checkpoint { stream, .. } | InFlight::Resign { stream } => (stream, false),
        };
        self.busy.remove(&stream);
        Some((stream, append))
    }
}

#[cfg(test)]
mod tests;
