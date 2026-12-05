//! The sync task when the hub refuses an append with `quota` (the account's
//! storage, or the room its tails may take on the hub): the append waits,
//! written ahead, for a back-off that grows to a bound, while the stream is
//! checkpointed — once a refusal — so the hub can trim the records it holds
//! and make the room. Driven a round at a time against a hub in memory that
//! counts what the account's tails hold, all together, as the hub does.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use droppen_proto::frame::Frame;
use droppen_proto::record::{self, SealedRecord, StreamId};
use droppen_proto::stream::Manifest;
use ed25519_dalek::SigningKey;
use futures_util::future::BoxFuture;
use serde_json::{json, Value};
use tokio::sync::mpsc;
use zeroize::Zeroizing;

use super::source::{DraftFeed, ListedSession, SessionRow, StreamSource, Transcript};
use super::store::Row;
use super::test_transcripts::{TestItems, TestRow, TestTranscript};
use super::{ms_iso, quota_wait, Event, Options, Sync, QUOTA_WAIT, QUOTA_WAIT_MAX};
use crate::bridge::Loopback;
use droppen_base::time::now_ms_u64;

const MK: [u8; 32] = [0x42; 32];
const MIN: Duration = Duration::from_secs(60);

/// One session, whose transcript a test grows.
struct Source {
    row: Value,
    items: Mutex<Vec<Value>>,
}

impl Source {
    fn new(items: usize) -> Self {
        let now = ms_iso(now_ms_u64());
        let source = Self {
            row: json!({
                "pinned": false, "id": "s1", "source": "claude", "scope": "owned", "server": "s", "title": "t",
                "cwd": null, "repoKey": null, "gitBranch": null, "updatedAt": now, "createdAt": now,
                "sizeBytes": 1, "filePath": "/x", "status": "idle", "activity": "idle", "resident": null,
                "claudeRoot": null, "accountId": null, "attentionAt": null, "unread": false, "unreadCount": 0,
            }),
            items: Mutex::new(Vec::new()),
        };
        source.grow(items);
        source
    }

    /// `n` more items at the transcript's end.
    fn grow(&self, n: usize) {
        self.grow_by(n, 0);
    }

    /// `n` more items of `pad` bytes or so.
    fn grow_by(&self, n: usize, pad: usize) {
        let mut items = self.items.lock().unwrap();
        let at = ms_iso(now_ms_u64());
        for _ in 0..n {
            let i = items.len();
            items.push(json!({
                "role": "assistant", "kind": "text", "text": format!("item {i} {}", "x".repeat(pad)), "detail": null,
                "toolName": null, "meta": null, "isError": false, "question": null, "timestamp": at, "truncated": false,
            }));
        }
    }
}

struct Listed {
    row: TestRow,
    items: Vec<Value>,
}

impl Listed {
    fn parse(&self) -> Option<Arc<dyn Transcript>> {
        Some(Arc::new(TestTranscript::new(Path::new("/tmp/quota.jsonl"), TestItems::of(self.items.clone()))))
    }
}

impl SessionRow for Listed {
    fn source(&self) -> &str {
        self.row.source()
    }
    fn id(&self) -> &str {
        self.row.id()
    }
    fn updated_at(&self) -> &str {
        self.row.updated_at()
    }
    fn owned(&self) -> bool {
        self.row.owned()
    }
    fn json(&self) -> Option<String> {
        self.row.json()
    }
}

impl ListedSession for Listed {
    fn signature(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(async move { Some(format!("{}:0", self.items.len())) })
    }
    fn transcript<'a>(&'a self, _sig: &'a str) -> BoxFuture<'a, Option<Arc<dyn Transcript>>> {
        Box::pin(async move { self.parse() })
    }
    fn read_transcript(&self) -> BoxFuture<'_, Option<Arc<dyn Transcript>>> {
        Box::pin(async move { self.parse() })
    }
}

impl StreamSource for Source {
    fn sessions(&self, _external: bool) -> BoxFuture<'_, Vec<Box<dyn ListedSession>>> {
        let listed = Listed {
            row: TestRow::of(self.row.clone()),
            items: self.items.lock().unwrap().clone(),
        };
        Box::pin(async move { vec![Box::new(listed) as Box<dyn ListedSession>] })
    }
    fn knows(&self, source: &str) -> bool {
        source == "claude"
    }
    fn drafts(&self, _source: &str, _id: &str) -> Option<Box<dyn DraftFeed>> {
        None
    }
}

/// A stream's tail on the hub: the records it holds, by seq.
#[derive(Default)]
struct Tail {
    next: u64,
    covered: u64,
    records: BTreeMap<u64, Vec<u8>>,
}

/// The hub's side of the streams: a CAS log per stream, an account-wide cap
/// on what the tails hold together (`quota` past it), a checkpoint that
/// covers whatever the account holds, and covered records that go when
/// [`Hub::trim`] says the grace is over.
struct Hub {
    cap: usize,
    tails: HashMap<StreamId, Tail>,
    pages: HashSet<[u8; 32]>,
    /// Pages over the account's storage: refused, and so is a checkpoint naming them.
    refuse_pages: bool,
    /// Every checkpoint refused with this code.
    checkpoint_refusal: Option<&'static str>,
    /// The next append refused with this code (once).
    append_refusal: Option<&'static str>,
}

fn ack(ch: u32, stream: StreamId, head: u64) -> Event {
    Event::Frame(Frame::Ack { ch, stream, head })
}

fn refused(ch: u32, stream: &StreamId, code: &str) -> Event {
    Event::Control(json!({"t": "stream_refused", "ch": ch, "stream": droppen_base::text::hex(&stream.0), "code": code}))
}

impl Hub {
    /// What the account's tails hold.
    fn held(&self) -> usize {
        self.tails.values().flat_map(|t| t.records.values()).map(Vec::len).sum()
    }

    fn take(&mut self, frame: Frame) -> Option<Event> {
        match frame {
            Frame::Append {
                ch,
                stream,
                expect_seq,
                records,
            } => {
                let held = self.held();
                let tail = self.tails.entry(stream).or_default();
                let n = records.len() as u64;
                let encoded: Vec<Vec<u8>> = records.iter().map(SealedRecord::encode).collect();
                if tail.next != expect_seq {
                    let retry = tail.next == expect_seq + n
                        && encoded
                            .iter()
                            .enumerate()
                            .all(|(i, e)| tail.records.get(&(expect_seq + i as u64)) == Some(e));
                    return Some(if retry {
                        ack(ch, stream, tail.next)
                    } else {
                        Event::Frame(Frame::Conflict { ch, stream, head: tail.next })
                    });
                }
                if let Some(code) = self.append_refusal.take() {
                    return Some(refused(ch, &stream, code));
                }
                if held + encoded.iter().map(Vec::len).sum::<usize>() > self.cap {
                    return Some(refused(ch, &stream, "quota"));
                }
                for (i, e) in encoded.into_iter().enumerate() {
                    tail.records.insert(expect_seq + i as u64, e);
                }
                tail.next = expect_seq + n;
                Some(ack(ch, stream, tail.next))
            }
            Frame::Page { hash, .. } => {
                if !self.refuse_pages {
                    self.pages.insert(hash);
                }
                None
            }
            Frame::Checkpoint {
                ch,
                stream,
                upto_seq,
                manifest,
            } => {
                if let Some(code) = self.checkpoint_refusal {
                    return Some(refused(ch, &stream, code));
                }
                let manifest = Manifest::decode(&manifest).unwrap();
                if !manifest.pages.iter().all(|p| self.pages.contains(p)) {
                    return Some(refused(ch, &stream, "missing_pages"));
                }
                let tail = self.tails.entry(stream).or_default();
                if upto_seq > tail.next {
                    *tail = Tail {
                        next: upto_seq,
                        covered: upto_seq,
                        records: BTreeMap::new(),
                    };
                    return Some(ack(ch, stream, upto_seq));
                }
                tail.covered = tail.covered.max(upto_seq);
                Some(ack(ch, stream, tail.next))
            }
            _ => None,
        }
    }

    /// The grace is over: the records a manifest covers go.
    fn trim(&mut self) {
        for tail in self.tails.values_mut() {
            let covered = tail.covered;
            tail.records.retain(|seq, _| *seq >= covered);
        }
    }
}

struct Rig {
    sync: Sync,
    hub: Hub,
    source: Arc<Source>,
    out: mpsc::UnboundedReceiver<Frame>,
    _text: mpsc::UnboundedReceiver<String>,
    _dir: tempfile::TempDir,
}

impl Rig {
    /// A sync task copying one session of `items` items, connected.
    async fn new(items: usize) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let files = crate::AgentFiles(dir.path().join("agent"));
        std::fs::create_dir_all(&files.0).unwrap();
        let source = Arc::new(Source::new(items));
        let options = Options {
            display_name: Some("m".into()),
            alarms: Vec::new(),
            changes: Vec::new(),
            committed: Arc::new(|_, _| true),
            controllers: Arc::new(|| None),
        };
        let loopback = Arc::new(Loopback::new(([127, 0, 0, 1], 9).into(), String::new()));
        let mut sync = Sync::new(&files, source.clone(), SigningKey::from_bytes(&[7; 32]), loopback, options);
        sync.writer.add_key(0, Zeroizing::new(MK));
        // No status stream here: its body asks this server and the CLIs.
        sync.last_status = Some(Instant::now());
        let (out_tx, out) = mpsc::unbounded_channel();
        let (text_tx, text) = mpsc::unbounded_channel();
        sync.on_event(Event::Connected(out_tx, text_tx)).await;
        Rig {
            sync,
            hub: Hub {
                cap: usize::MAX,
                tails: HashMap::new(),
                pages: HashSet::new(),
                refuse_pages: false,
                checkpoint_refusal: None,
                append_refusal: None,
            },
            source,
            out,
            _text: text,
            _dir: dir,
        }
    }

    fn stream(&self) -> StreamId {
        record::stream_id(&MK, "claude", "s1").unwrap()
    }

    fn session(&self) -> Row {
        self.sync.writer.store.get(&self.stream()).unwrap()
    }

    /// How many of the transcript's items the copy holds, of how many.
    fn copied(&self) -> (usize, usize) {
        let end = super::content::SessionCursor::parse(&self.session().cursor).map_or(0, |c| c.end);
        (end, self.source.items.lock().unwrap().len())
    }

    /// Rounds until the copy holds the whole transcript (at most `max`),
    /// an append at most each round; how many it took.
    async fn catch_up(&mut self, max: usize) -> usize {
        let s = self.stream();
        for rounds in 0..=max {
            let (end, len) = self.copied();
            if end == len {
                return rounds;
            }
            let sent = self.round().await;
            assert!(appends(&sent, s).len() <= 1, "an append at a time");
        }
        panic!("not caught up after {max} rounds: {:?}", self.copied());
    }

    /// The frames sent, each answered by the hub and the answer fed back,
    /// until nothing more is sent.
    async fn settle(&mut self) -> Vec<Frame> {
        let mut sent = Vec::new();
        loop {
            let mut frames = Vec::new();
            while let Ok(frame) = self.out.try_recv() {
                frames.push(frame);
            }
            if frames.is_empty() {
                return sent;
            }
            for frame in frames {
                sent.push(frame.clone());
                if let Some(answer) = self.hub.take(frame) {
                    self.sync.on_event(answer).await;
                }
            }
        }
    }

    /// One round of the task (the list compared now), and what came of it.
    async fn round(&mut self) -> Vec<Frame> {
        self.sync.last_list = None;
        self.sync.round().await;
        self.settle().await
    }

    async fn reconnect(&mut self) -> Vec<Frame> {
        self.sync.on_event(Event::Disconnected).await;
        let (out_tx, out) = mpsc::unbounded_channel();
        let (text_tx, text) = mpsc::unbounded_channel();
        self.out = out;
        self._text = text;
        self.sync.on_event(Event::Connected(out_tx, text_tx)).await;
        self.settle().await
    }

    /// The session's append waited its time.
    fn wait_over(&mut self) {
        let stream = self.stream();
        self.sync.held.get_mut(&stream).expect("held").until = Instant::now();
    }

    /// How long the session's append waits from now.
    fn waits(&self) -> Duration {
        self.sync.held[&self.stream()].until.saturating_duration_since(Instant::now())
    }

    /// A session with records the hub holds past its manifest, and the
    /// account full: the next change is refused with `quota`.
    async fn refused(items: usize) -> (Rig, Vec<SealedRecord>) {
        let mut r = Rig::new(items).await;
        let s = r.stream();
        r.round().await;
        r.source.grow(2);
        r.round().await;
        let row = r.session();
        assert_eq!((row.next_seq, row.tail_records, row.manifest_upto), (2, 2, None));
        r.hub.cap = r.hub.held();
        r.source.grow(2);
        let sent = r.round().await;
        let appends = appends(&sent, s);
        assert_eq!(appends.len(), 1, "one append, refused");
        let row = r.session();
        assert_eq!(row.pending.as_ref().map(|p| &p.records), Some(&appends[0]), "kept written ahead");
        assert_eq!(row.next_seq, 2, "nothing moved");
        (r, appends[0].clone())
    }
}

/// The records of the appends sent for `stream`.
fn appends(sent: &[Frame], stream: StreamId) -> Vec<Vec<SealedRecord>> {
    sent.iter()
        .filter_map(|f| match f {
            Frame::Append { stream: s, records, .. } if *s == stream => Some(records.clone()),
            _ => None,
        })
        .collect()
}

/// Where the checkpoints sent for `stream` stand.
fn checkpoints(sent: &[Frame], stream: StreamId) -> Vec<u64> {
    sent.iter()
        .filter_map(|f| match f {
            Frame::Checkpoint { stream: s, upto_seq, .. } if *s == stream => Some(*upto_seq),
            _ => None,
        })
        .collect()
}

/// Appends, pages and checkpoints sent for `stream` (heads aside).
fn writes(sent: &[Frame], stream: StreamId) -> usize {
    sent.iter()
        .filter(|f| match f {
            Frame::Append { stream: s, .. } | Frame::Page { stream: s, .. } | Frame::Checkpoint { stream: s, .. } => *s == stream,
            _ => false,
        })
        .count()
}

#[test]
fn an_append_refused_for_quota_waits_ten_minutes_then_twice_as_long_up_to_half_an_hour() {
    assert_eq!(QUOTA_WAIT, 10 * MIN);
    assert_eq!(QUOTA_WAIT_MAX, 30 * MIN);
    let waits: Vec<Duration> = (1..=6).map(quota_wait).collect();
    assert_eq!(waits, [10 * MIN, 20 * MIN, 30 * MIN, 30 * MIN, 30 * MIN, 30 * MIN]);
    assert_eq!(quota_wait(0), QUOTA_WAIT);
    assert_eq!(quota_wait(u32::MAX), QUOTA_WAIT_MAX);
}

/// The account is full: the session's next append is refused with `quota`.
/// It stays written ahead and waits; the stream is checkpointed at once over
/// the records the hub holds; nothing more is sent while it waits — not on
/// later rounds, not after a reconnect. Once the hub trimmed what the
/// checkpoint covers, the very same append goes, once, and the stream
/// carries on; the records the manifest covers never go again.
#[tokio::test]
async fn a_stream_refused_for_quota_is_checkpointed_and_its_append_goes_once_there_is_room() {
    let (mut r, refused) = Rig::refused(3).await;
    let s = r.stream();
    assert!(r.sync.quota_waiting(&s));
    assert!(r.waits() > QUOTA_WAIT - MIN && r.waits() <= QUOTA_WAIT);

    let sent = r.round().await;
    assert!(appends(&sent, s).is_empty(), "the append waits");
    assert_eq!(checkpoints(&sent, s), [2], "a checkpoint at the stream's own position");
    let row = r.session();
    assert_eq!((row.next_seq, row.manifest_upto, row.tail_records), (2, Some(2), 0), "the records the hub held are covered");
    assert_eq!(row.pending.as_ref().map(|p| &p.records), Some(&refused), "still written ahead, as it was");
    assert_eq!(r.hub.tails[&s].covered, 2);

    for _ in 0..3 {
        assert_eq!(writes(&r.round().await, s), 0, "nothing more while it waits");
    }
    assert_eq!(writes(&r.reconnect().await, s), 0, "not even after a reconnect");
    assert_eq!(writes(&r.round().await, s), 0);

    let full = r.hub.held();
    r.hub.trim();
    assert!(r.hub.held() < full, "the hub trimmed what the checkpoint covers");
    r.wait_over();
    let sent = r.round().await;
    assert_eq!(appends(&sent, s), [refused.clone()], "the same bytes, once");
    assert!(checkpoints(&sent, s).is_empty());
    let row = r.session();
    assert_eq!((row.next_seq, row.tail_records, row.pending.is_none()), (3, 1, true));
    assert!(!r.sync.held.contains_key(&s), "nothing waits any more");
    assert_eq!(
        r.hub.tails[&s].records.keys().copied().collect::<Vec<_>>(),
        [2],
        "the covered records went, and none came again"
    );
    assert_eq!(r.hub.tails[&s].records[&2], refused[0].encode());

    r.source.grow(1);
    let sent = r.round().await;
    assert_eq!(appends(&sent, s).len(), 1, "and it carries on");
    assert_eq!(r.session().next_seq, 4);
}

/// Refused again and again (the account stays full): each time the append
/// waits longer, up to [`QUOTA_WAIT_MAX`], and goes again only then — once —
/// and the stream is checkpointed only the first time, when it had records
/// the hub held past its manifest.
#[tokio::test]
async fn an_append_refused_again_and_again_waits_longer_up_to_a_bound_and_is_not_checkpointed_again() {
    let (mut r, refused) = Rig::refused(3).await;
    let s = r.stream();
    let sent = r.round().await;
    assert_eq!(checkpoints(&sent, s), [2]);
    let mut waited = vec![QUOTA_WAIT];
    for refusals in 2..=5 {
        r.wait_over();
        let sent = r.round().await;
        assert_eq!(appends(&sent, s), [refused.clone()], "sent again, as it was");
        assert!(checkpoints(&sent, s).is_empty());
        assert_eq!(r.sync.held[&s].refusals, refusals);
        let wait = quota_wait(refusals);
        assert!(r.waits() > wait - MIN && r.waits() <= wait);
        waited.push(wait);
        for _ in 0..2 {
            assert_eq!(writes(&r.round().await, s), 0, "no checkpoint: nothing it holds is uncovered");
        }
    }
    assert_eq!(waited, [10 * MIN, 20 * MIN, 30 * MIN, 30 * MIN, 30 * MIN]);
    assert_eq!(r.session().pending.map(|p| p.records), Some(refused));
}

/// Over the account's storage the checkpoint's pages are refused, and so is
/// the checkpoint: a stream whose append waits is not checkpointed again
/// every round, nor every minute — not even with a tail due a checkpoint
/// anyway — but once more when the append is refused again.
#[tokio::test]
async fn a_checkpoint_refused_too_is_tried_again_only_when_the_append_is() {
    let mut r = Rig::new(1).await;
    let s = r.stream();
    r.hub.refuse_pages = true;
    r.round().await;
    let records = super::compaction().records;
    while r.session().tail_records <= records {
        r.source.grow(1);
        r.sync.retry_at.clear();
        r.round().await;
    }
    let row = r.session();
    assert!(row.manifest_upto.is_none(), "a tail due a checkpoint, which the storage refuses");
    r.hub.cap = r.hub.held();
    r.source.grow(1);
    r.sync.retry_at.clear();
    let sent = r.round().await;
    assert_eq!(appends(&sent, s).len(), 1);
    assert!(r.sync.quota_waiting(&s), "refused with `quota`");
    let sent = r.round().await;
    assert_eq!(checkpoints(&sent, s), [row.next_seq]);
    assert_eq!(r.session().manifest_upto, None, "refused: missing pages");
    for _ in 0..3 {
        // Past the refused checkpoint's own back-off, and a minute after it.
        r.sync.retry_at.clear();
        r.sync.writer.store.touch_checkpoint(&s, 0);
        assert_eq!(writes(&r.round().await, s), 0, "not again before the append");
    }
    r.wait_over();
    let sent = r.round().await;
    assert_eq!((appends(&sent, s).len(), checkpoints(&sent, s).len()), (1, 0), "the append goes again, and is refused");
    r.hub.refuse_pages = false;
    r.sync.retry_at.clear();
    let sent = r.round().await;
    assert_eq!(checkpoints(&sent, s), [row.next_seq], "and the stream is checkpointed once more");
    assert_eq!(r.session().manifest_upto, Some(row.next_seq));
}

/// What the hub refuses with `quota` that is not an append (a checkpoint of
/// a new stream, the account at as many streams as it may have) is left
/// alone for ten minutes, as before: nothing is written ahead for it.
#[tokio::test]
async fn a_checkpoint_refused_for_quota_backs_off_as_before() {
    let mut r = Rig::new(0).await;
    let s = r.stream();
    r.hub.checkpoint_refusal = Some("quota");
    // A history past `PAGES_OVER` goes up as pages and a checkpoint.
    r.source.grow_by(3, super::PAGES_OVER);
    let sent = r.round().await;
    assert_eq!(checkpoints(&sent, s).len(), 1);
    assert!(appends(&sent, s).is_empty());
    assert!(!r.sync.held.contains_key(&s), "nothing written ahead waits");
    let wait = r.sync.retry_at[&s].saturating_duration_since(Instant::now());
    assert!(wait > QUOTA_WAIT - MIN && wait <= QUOTA_WAIT);
    for _ in 0..3 {
        assert_eq!(writes(&r.round().await, s), 0);
    }
}

/// What piled up behind a held append is more than one `APPEND` holds: once
/// there is room it goes an `APPEND` a round, after each one's `ACK`, though
/// the transcript does not change again — and then nothing more is sent.
#[tokio::test]
async fn a_backlog_bigger_than_one_append_goes_round_after_round_without_a_change() {
    let (mut r, refused) = Rig::refused(3).await;
    let s = r.stream();
    r.source.grow_by(24, 8_000);
    assert_eq!(checkpoints(&r.round().await, s), [2]);
    r.hub.trim();
    r.hub.cap = usize::MAX;
    r.wait_over();
    assert_eq!(appends(&r.round().await, s), [refused]);
    let rounds = r.catch_up(20).await;
    assert!(rounds >= 3, "more than one append's worth: {rounds} rounds");
    for _ in 0..3 {
        assert_eq!(writes(&r.round().await, s), 0, "and then nothing more");
    }
}

/// An append refused with `compact` goes, and the stream is checkpointed
/// first — the session appends nothing before the checkpoint — and then
/// the delta goes again, though the transcript did not change since.
#[tokio::test]
async fn an_append_refused_for_compact_goes_again_after_the_checkpoint() {
    let mut r = Rig::new(3).await;
    let s = r.stream();
    r.round().await;
    r.source.grow_by(24, 8_000);
    r.hub.append_refusal = Some("compact");
    let sent = r.round().await;
    assert_eq!(appends(&sent, s).len(), 1);
    assert!(r.session().pending.is_none(), "the refused append went");
    let sent = r.round().await;
    assert_eq!((appends(&sent, s).len(), checkpoints(&sent, s)), (0, vec![1]), "the checkpoint first");
    r.catch_up(20).await;
    // And when the refused append held the whole delta.
    r.source.grow(2);
    r.hub.append_refusal = Some("compact");
    let sent = r.round().await;
    assert_eq!(appends(&sent, s).len(), 1);
    let at = r.session().next_seq;
    assert_eq!(checkpoints(&r.round().await, s), [at]);
    assert_eq!(r.catch_up(2).await, 1, "the delta again, once");
}
