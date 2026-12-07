//! The sync task when the hub refuses an append with `quota` (the account's
//! storage, or the room its tails may take on the hub): the append waits,
//! written ahead, for a back-off that grows to a bound, while the stream is
//! checkpointed — once a refusal — so the hub can trim the records it holds
//! and make the room. Driven a round at a time against a hub in memory that
//! counts what the account's tails hold, all together, as the hub does.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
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

use super::source::{CompactionTranscript, DraftFeed, ListedSession, SessionRow, StreamSource, Transcript};
use super::store::Row;
use super::test_transcripts::{TestItems, TestRow, TestTranscript};
use super::{ms_iso, quota_wait, Budget, Event, Options, Sync, BACKFILL_BYTES_PER_SEC, MAX_IN_FLIGHT, QUOTA_WAIT, QUOTA_WAIT_MAX};
use crate::bridge::Loopback;
use droppen_base::time::now_ms_u64;

pub(super) const MK: [u8; 32] = [0x42; 32];
const MIN: Duration = Duration::from_secs(60);
/// A hub with default settings trims what a checkpoint covers this long after it…
const HUB_GRACE: Duration = Duration::from_secs(10 * 60);
/// …at its next sweep, one this often.
const HUB_SWEEP: Duration = Duration::from_secs(30);

/// The sessions `s1`, `s2`, …: their rows, and the transcripts a test grows.
pub(super) struct Source {
    pub(super) sessions: Mutex<Vec<(Value, Vec<Value>)>>,
    /// Archived sessions omitted from `sessions()` but still readable via
    /// `transcript_for_compaction`: `id -> (transcript_path, items)`.
    pub(super) archived: Mutex<HashMap<String, (PathBuf, Vec<Value>)>>,
}

impl Source {
    /// One session of `items` items.
    pub(super) fn new(items: usize) -> Self {
        Self::many(1, items)
    }

    /// `sessions` sessions of `items` items each.
    pub(super) fn many(sessions: usize, items: usize) -> Self {
        let now = ms_iso(now_ms_u64());
        let rows = (1..=sessions)
            .map(|k| {
                let row = json!({
                    "pinned": false, "id": format!("s{k}"), "source": "claude", "scope": "owned", "server": "s", "title": "t",
                    "cwd": null, "repoKey": null, "gitBranch": null, "updatedAt": now, "createdAt": now,
                    "sizeBytes": 1, "filePath": "/x", "status": "idle", "activity": "idle", "resident": null,
                    "claudeRoot": null, "accountId": null, "attentionAt": null, "unread": false, "unreadCount": 0,
                });
                (row, Vec::new())
            })
            .collect();
        let source = Self {
            sessions: Mutex::new(rows),
            archived: Mutex::new(HashMap::new()),
        };
        source.grow(items);
        source
    }

    /// Archive session `id`: remove it from `sessions()` while keeping its
    /// transcript readable at `path` (same path as Claude, or a moved path as
    /// ACP/Codex).
    pub(super) fn archive(&self, id: &str, path: PathBuf) {
        let mut sessions = self.sessions.lock().unwrap();
        let idx = sessions
            .iter()
            .position(|(row, _)| row["id"].as_str() == Some(id))
            .expect("session to archive");
        let (_, items) = sessions.remove(idx);
        self.archived.lock().unwrap().insert(id.to_string(), (path, items));
    }

    /// `n` more items at the end of every transcript.
    pub(super) fn grow(&self, n: usize) {
        self.grow_by(n, 0);
    }

    /// `n` more items of `pad` bytes or so, in every transcript.
    pub(super) fn grow_by(&self, n: usize, pad: usize) {
        let at = ms_iso(now_ms_u64());
        for (_, items) in self.sessions.lock().unwrap().iter_mut() {
            for _ in 0..n {
                let i = items.len();
                items.push(json!({
                    "role": "assistant", "kind": "text", "text": format!("item {i} {}", "x".repeat(pad)), "detail": null,
                    "toolName": null, "meta": null, "isError": false, "question": null, "timestamp": at, "truncated": false,
                }));
            }
        }
    }

    /// Every session's title, as the session list shows it (the index's rows).
    fn retitle(&self, title: &str) {
        for (row, _) in self.sessions.lock().unwrap().iter_mut() {
            row["title"] = json!(title);
        }
    }

    /// How many items `s1` holds.
    fn len(&self) -> usize {
        self.sessions.lock().unwrap()[0].1.len()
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
        let listed: Vec<Box<dyn ListedSession>> = self
            .sessions
            .lock()
            .unwrap()
            .iter()
            .map(|(row, items)| {
                Box::new(Listed {
                    row: TestRow::of(row.clone()),
                    items: items.clone(),
                }) as Box<dyn ListedSession>
            })
            .collect();
        Box::pin(async move { listed })
    }
    fn knows(&self, source: &str) -> bool {
        source == "claude"
    }
    fn drafts(&self, _source: &str, _id: &str) -> Option<Box<dyn DraftFeed>> {
        None
    }
    fn transcript_for_compaction<'a>(&'a self, source: &'a str, id: &'a str) -> BoxFuture<'a, CompactionTranscript> {
        let active = self
            .sessions
            .lock()
            .unwrap()
            .iter()
            .find(|(row, _)| row["source"].as_str() == Some(source) && row["id"].as_str() == Some(id))
            .map(|(_, items)| items.clone());
        if let Some(items) = active {
            let sig = format!("{}:0", items.len());
            let transcript: Arc<dyn Transcript> = Arc::new(TestTranscript::new(Path::new("/tmp/quota.jsonl"), TestItems::of(items)));
            return Box::pin(async move {
                CompactionTranscript::Ready {
                    transcript,
                    sig,
                    archived: false,
                }
            });
        }
        let archived = (source == "claude")
            .then(|| self.archived.lock().unwrap().get(id).cloned())
            .flatten();
        Box::pin(async move {
            match archived {
                Some((path, items)) => {
                    let sig = format!("{}:0", items.len());
                    let transcript: Arc<dyn Transcript> = Arc::new(TestTranscript::new(&path, TestItems::of(items)));
                    CompactionTranscript::Ready {
                        transcript,
                        sig,
                        archived: true,
                    }
                }
                None => CompactionTranscript::Missing,
            }
        })
    }
}

/// A stream's tail on the hub: the records it holds, by seq.
#[derive(Default)]
pub(super) struct Tail {
    pub(super) next: u64,
    pub(super) covered: u64,
    pub(super) records: BTreeMap<u64, Vec<u8>>,
}

/// The hub's side of the streams: a CAS log per stream, an account-wide cap
/// on what the tails hold together (`quota` past it), a checkpoint that
/// covers whatever the account holds, and covered records that go when
/// [`Hub::trim`] says the grace is over.
pub(super) struct Hub {
    pub(super) cap: usize,
    pub(super) tails: HashMap<StreamId, Tail>,
    pub(super) pages: HashSet<[u8; 32]>,
    /// Pages over the account's storage: refused, and so is a checkpoint naming them.
    pub(super) refuse_pages: bool,
    /// Every checkpoint refused with this code.
    pub(super) checkpoint_refusal: Option<&'static str>,
    /// The next append refused with this code (once).
    pub(super) append_refusal: Option<&'static str>,
}

fn ack(ch: u32, stream: StreamId, head: u64) -> Event {
    Event::Frame(Frame::Ack { ch, stream, head })
}

fn refused(ch: u32, stream: &StreamId, code: &str) -> Event {
    Event::Control(json!({"t": "stream_refused", "ch": ch, "stream": droppen_base::text::hex(&stream.0), "code": code}))
}

impl Hub {
    /// What the account's tails hold.
    pub(super) fn held(&self) -> usize {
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
    pub(super) fn trim(&mut self) {
        for tail in self.tails.values_mut() {
            let covered = tail.covered;
            tail.records.retain(|seq, _| *seq >= covered);
        }
    }
}

pub(super) struct Rig {
    pub(super) sync: Sync,
    pub(super) hub: Hub,
    pub(super) source: Arc<Source>,
    pub(super) files: crate::AgentFiles,
    pub(super) out: mpsc::UnboundedReceiver<Frame>,
    pub(super) _text: mpsc::UnboundedReceiver<String>,
    pub(super) _dir: tempfile::TempDir,
}

/// A sync task over `files`, connected: what a start of the agent makes.
async fn start(files: &crate::AgentFiles, source: Arc<Source>) -> (Sync, mpsc::UnboundedReceiver<Frame>, mpsc::UnboundedReceiver<String>) {
    let options = Options {
        display_name: Some("m".into()),
        alarms: Vec::new(),
        changes: Vec::new(),
        committed: Arc::new(|_, _| true),
        controllers: Arc::new(|| None),
    };
    let loopback = Arc::new(Loopback::new(([127, 0, 0, 1], 9).into(), String::new()));
    let mut sync = Sync::new(files, source, SigningKey::from_bytes(&[7; 32]), loopback, options);
    sync.writer.add_key(0, Zeroizing::new(MK));
    // No status stream here: its body asks this server and the CLIs.
    sync.last_status = Some(Instant::now());
    let (out_tx, out) = mpsc::unbounded_channel();
    let (text_tx, text) = mpsc::unbounded_channel();
    sync.on_event(Event::Connected(out_tx, text_tx)).await;
    (sync, out, text)
}

impl Rig {
    /// A sync task copying one session of `items` items, connected.
    async fn new(items: usize) -> Rig {
        Rig::with(Source::new(items)).await
    }

    /// A sync task copying `source`'s sessions, connected.
    pub(super) async fn with(source: Source) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let files = crate::AgentFiles(dir.path().join("agent"));
        std::fs::create_dir_all(&files.0).unwrap();
        let source = Arc::new(source);
        let (sync, out, text) = start(&files, source.clone()).await;
        Rig {
            sync,
            files,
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
        self.stream_of(1)
    }

    pub(super) fn stream_of(&self, session: usize) -> StreamId {
        record::stream_id(&MK, "claude", &format!("s{session}")).unwrap()
    }

    /// The agent stops and starts again over the same files (what it kept in
    /// memory is gone), connected; what it sent on connecting, answered.
    async fn restart(&mut self) -> Vec<Frame> {
        let (sync, out, text) = start(&self.files, self.source.clone()).await;
        self.sync = sync;
        self.out = out;
        self._text = text;
        self.settle().await
    }

    /// The hub's `plan` message: `usage` of `storage` bytes used.
    pub(super) async fn plan(&mut self, usage: u64, storage: u64) {
        let plan = json!({"t": "plan", "plan": "free", "retention_days": 30, "storage_bytes": storage, "usage_bytes": usage});
        self.sync.on_event(Event::Control(plan)).await;
    }

    fn session(&self) -> Row {
        self.sync.writer.store.get(&self.stream()).unwrap()
    }

    /// How many of the transcript's items the copy holds, of how many.
    fn copied(&self) -> (usize, usize) {
        let end = super::content::SessionCursor::parse(&self.session().cursor).map_or(0, |c| c.end);
        (end, self.source.len())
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
    pub(super) async fn settle(&mut self) -> Vec<Frame> {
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
    pub(super) async fn round(&mut self) -> Vec<Frame> {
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
        self.wait_over_of(self.stream());
    }

    pub(super) fn wait_over_of(&mut self, stream: StreamId) {
        self.sync.held.get_mut(&stream).expect("held").until = Instant::now();
    }

    /// How long the session's append waits from now.
    fn waits(&self) -> Duration {
        self.sync.held[&self.stream()].until.saturating_duration_since(Instant::now())
    }

    /// The frames sent so far, not answered: the link takes them with it.
    pub(super) fn drain(&mut self) -> Vec<Frame> {
        let mut frames = Vec::new();
        while let Ok(frame) = self.out.try_recv() {
            frames.push(frame);
        }
        frames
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
pub(super) fn appends(sent: &[Frame], stream: StreamId) -> Vec<Vec<SealedRecord>> {
    sent.iter()
        .filter_map(|f| match f {
            Frame::Append { stream: s, records, .. } if *s == stream => Some(records.clone()),
            _ => None,
        })
        .collect()
}

/// Where the checkpoints sent for `stream` stand.
pub(super) fn checkpoints(sent: &[Frame], stream: StreamId) -> Vec<u64> {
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

/// The first wait outlasts the hub's trim of what the checkpoint taken
/// meanwhile covers — a wait that came back just before it would be
/// refused again and wait twice as long — and each later one is twice as
/// long, up to half an hour; each a tenth longer at most, at random.
#[test]
fn an_append_refused_for_quota_waits_past_the_hubs_trim_then_twice_as_long_up_to_half_an_hour() {
    assert!(quota_wait(1, 0.0) > HUB_GRACE + HUB_SWEEP, "the first resend comes after the trim");
    assert_eq!(QUOTA_WAIT_MAX, 30 * MIN);
    let top = QUOTA_WAIT_MAX.mul_f64(10.0 / 11.0);
    let base: Vec<Duration> = (1..=6).map(|n| quota_wait(n, 0.0)).collect();
    assert_eq!(base, [11 * MIN, 22 * MIN, top, top, top, top]);
    for (n, base) in (1..=6).zip(base) {
        let most = quota_wait(n, 0.999_999);
        assert!(most >= base && most <= base.mul_f64(1.1) && most <= QUOTA_WAIT_MAX, "{n}: {most:?}");
    }
    assert_eq!(quota_wait(1, 0.5), QUOTA_WAIT + QUOTA_WAIT / 20);
    assert_eq!(quota_wait(2, 0.999_999).as_secs(), 22 * 66 - 1, "a tenth more at most");
    assert_eq!(quota_wait(0, 0.0), QUOTA_WAIT);
    // Still spread at the bound: from a tenth under it, up to it.
    for n in [5, 40, u32::MAX] {
        let (least, most) = (quota_wait(n, 0.0), quota_wait(n, 1.0));
        assert!(least < 28 * MIN && most > QUOTA_WAIT_MAX - Duration::from_secs(1) && most <= QUOTA_WAIT_MAX, "{n}: {least:?}..{most:?}");
    }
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
    assert!(r.waits() > QUOTA_WAIT - MIN && r.waits() <= QUOTA_WAIT.mul_f64(1.1));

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
    assert_eq!(appends(&sent, s), std::slice::from_ref(&refused), "the same bytes, once");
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
        assert_eq!(appends(&sent, s), std::slice::from_ref(&refused), "sent again, as it was");
        assert!(checkpoints(&sent, s).is_empty());
        assert_eq!(r.sync.held[&s].refusals, refusals);
        let wait = quota_wait(refusals, 0.0);
        assert!(r.waits() > wait - MIN && r.waits() <= quota_wait(refusals, 0.999_999), "{:?}", r.waits());
        waited.push(wait);
        for _ in 0..2 {
            assert_eq!(writes(&r.round().await, s), 0, "no checkpoint: nothing it holds is uncovered");
        }
    }
    let top = QUOTA_WAIT_MAX.mul_f64(10.0 / 11.0);
    assert_eq!(waited, [11 * MIN, 22 * MIN, top, top, top]);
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
    assert!(wait > 9 * MIN && wait <= 10 * MIN, "ten minutes, as before: {wait:?}");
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

/// The wait counts again from the checkpoint's `ACK`: a checkpoint that took
/// long to go still has the append go after the trim it makes way for.
#[tokio::test]
async fn the_wait_counts_again_from_the_checkpoint() {
    let (mut r, _) = Rig::refused(3).await;
    let s = r.stream();
    // Most of the wait went by before the checkpoint was answered.
    r.sync.held.get_mut(&s).unwrap().until = Instant::now() + MIN;
    assert_eq!(checkpoints(&r.round().await, s), [2]);
    assert!(r.waits() > QUOTA_WAIT - MIN, "a whole wait from the checkpoint: {:?}", r.waits());
}

/// Streams refused together do not go again together: each waits up to a
/// tenth longer at random, and their appends go again within the requests
/// in flight and the byte budget, like any write.
#[tokio::test]
async fn appends_refused_together_go_again_spread_out_and_within_the_limits() {
    let sessions = 8;
    // Histories that go up as pages: nothing uncovered, so no checkpoint
    // (and its wait from the `ACK`) comes into it.
    let source = Source::many(sessions, 0);
    source.grow_by(3, super::PAGES_OVER);
    let mut r = Rig::with(source).await;
    let streams: Vec<StreamId> = (1..=sessions).map(|k| r.stream_of(k)).collect();
    let copied = |r: &Rig| streams.iter().filter(|s| r.sync.writer.store.get(s).is_some_and(|row| row.manifest_upto.is_some() || row.next_seq > 0)).count();
    for _ in 0..10 {
        if copied(&r) == sessions {
            break;
        }
        r.round().await;
    }
    assert_eq!(copied(&r), sessions);
    r.hub.cap = r.hub.held();
    r.source.grow(1);
    for _ in 0..10 {
        r.round().await;
    }
    assert!(streams.iter().all(|s| r.sync.writer.store.get(s).is_some_and(|row| row.tail_records == 0)));
    let untils: Vec<Instant> = streams.iter().map(|s| r.sync.held[s].until).collect();
    let spread = *untils.iter().max().unwrap() - *untils.iter().min().unwrap();
    assert!(spread > Duration::from_secs(2), "refused together, going again apart: {spread:?}");

    r.hub.cap = usize::MAX;
    for s in &streams {
        r.wait_over_of(*s);
    }
    let resent = |sent: &[Frame]| streams.iter().map(|s| appends(sent, *s).len()).sum::<usize>();
    // No byte budget left: nothing goes.
    r.sync.budget.tokens = -1e12;
    assert_eq!(resent(&r.round().await), 0, "within the byte budget");
    // Budget for a byte, refilled at a byte a second: the first resend
    // spends it, and the rest wait.
    r.sync.budget = Budget {
        rate: 1.0,
        tokens: 1.0,
        at: Instant::now(),
    };
    assert_eq!(resent(&r.round().await), 1, "a resend spends the budget");
    r.sync.budget = Budget::new(BACKFILL_BYTES_PER_SEC);
    // On reconnecting as on a round: as many as the requests in flight allow.
    assert_eq!(resent(&r.reconnect().await), MAX_IN_FLIGHT, "within the requests in flight on reconnecting");
    assert_eq!(resent(&r.round().await), sessions - 1 - MAX_IN_FLIGHT, "the rest at the next round");
    assert!(streams.iter().all(|s| r.sync.writer.store.get(s).is_some_and(|row| row.pending.is_none())));
}

/// A resend due goes first in a round: the new writes of other sessions do
/// not take the requests in flight before it.
#[tokio::test]
async fn a_resend_goes_before_new_writes() {
    let sessions = 6;
    let mut r = Rig::with(Source::many(sessions, 3)).await;
    for _ in 0..4 {
        r.round().await;
    }
    let s = r.stream();
    // `s1` comes first in the list: the next append refused is its.
    r.source.grow(1);
    r.hub.append_refusal = Some("quota");
    r.round().await;
    assert!(r.sync.quota_waiting(&s));
    r.round().await;
    r.wait_over();
    // Every other session has something new to write as well.
    r.source.grow(1);
    let sent = r.round().await;
    assert_eq!(appends(&sent, s).len(), 1, "the resend went");
    let others: usize = (2..=sessions).map(|k| appends(&sent, r.stream_of(k)).len()).sum();
    assert_eq!(others, MAX_IN_FLIGHT - 1, "and the new writes after it");
}

/// The plan an earlier connection (or run) heard says nothing of now: the
/// storage counts as full only as the hub said it on this connection.
#[tokio::test]
async fn only_a_plan_heard_on_this_connection_says_the_storage_is_full() {
    let (mut r, _) = Rig::refused(3).await;
    let s = r.stream();
    r.plan(2_000_000, 1_000_000).await;
    assert_eq!(writes(&r.round().await, s), 0, "full: no checkpoint");
    r.reconnect().await;
    assert_eq!(checkpoints(&r.round().await, s), [2], "no plan heard since: checkpointed");
}

/// A held stream's checkpoint refused for something else backs off as that
/// refusal says: taken again after a reconnect, it waits until then.
#[tokio::test]
async fn a_held_checkpoint_taken_again_after_a_reconnect_waits_out_its_back_off() {
    let (mut r, _) = Rig::refused(3).await;
    let s = r.stream();
    r.hub.checkpoint_refusal = Some("invalid");
    assert_eq!(checkpoints(&r.round().await, s), [2]);
    assert!(r.sync.backing_off(&s), "an hour, for `invalid`");
    r.hub.checkpoint_refusal = None;
    r.reconnect().await;
    for _ in 0..3 {
        assert_eq!(writes(&r.round().await, s), 0, "not while it backs off");
    }
    r.sync.retry_at.clear();
    assert_eq!(checkpoints(&r.round().await, s), [2], "then");
    assert_eq!(r.session().manifest_upto, Some(2));
}

/// A first copy bigger than one `APPEND` (not big enough for pages) goes
/// round after round too, though the transcript does not change.
#[tokio::test]
async fn a_first_copy_bigger_than_one_append_goes_round_after_round() {
    let mut r = Rig::new(0).await;
    let s = r.stream();
    r.source.grow_by(3, 20_000);
    let sent = r.round().await;
    assert_eq!((appends(&sent, s).len(), checkpoints(&sent, s).len()), (1, 0), "records, not pages");
    assert!(r.copied().0 < r.source.len(), "one append did not hold it: {:?}", r.copied());
    assert!(r.catch_up(5).await >= 1);
}

/// The index held: its append (new rows) is refused, it is checkpointed over
/// the rows the hub acknowledged, and the append goes after, adding its rows.
#[tokio::test]
async fn an_index_append_refused_for_quota_is_checkpointed_and_goes_after() {
    let mut r = Rig::new(3).await;
    let index = record::stream_id(&MK, droppen_proto::stream::INDEX_SOURCE, "").unwrap();
    r.round().await;
    assert!(r.sync.writer.store.get(&index).is_some_and(|row| row.tail_records > 0));
    r.hub.cap = r.hub.held();
    r.source.retitle("renamed");
    let sent = r.round().await;
    assert_eq!(appends(&sent, index).len(), 1);
    assert!(r.sync.quota_waiting(&index));
    let at = r.sync.writer.store.get(&index).unwrap().next_seq;
    assert_eq!(checkpoints(&r.round().await, index), [at]);
    let row = r.sync.writer.store.get(&index).unwrap();
    assert_eq!((row.manifest_upto, row.tail_records, row.pending.is_some()), (Some(at), 0, true));
    let rows = r.sync.writer.store.index_rows();
    assert!(!rows.is_empty() && rows.values().all(|json| !json.contains("renamed")), "the acknowledged rows only");
    r.hub.trim();
    r.hub.cap = usize::MAX;
    r.wait_over_of(index);
    assert_eq!(appends(&r.round().await, index).len(), 1);
    assert!(r.sync.writer.store.get(&index).unwrap().pending.is_none());
    let rows = r.sync.writer.store.index_rows();
    assert!(!rows.is_empty() && rows.values().all(|json| json.contains("renamed")), "then its rows");
}

/// A restart forgets the wait: the append goes again on connecting, is
/// refused, waits the first wait again, and — its records still uncovered —
/// the stream is checkpointed once more.
#[tokio::test]
async fn a_restart_forgets_the_wait_and_sends_the_append_once_more() {
    let (mut r, refused) = Rig::refused(3).await;
    let s = r.stream();
    let sent = r.restart().await;
    assert_eq!(appends(&sent, s), std::slice::from_ref(&refused), "sent on connecting");
    assert_eq!(r.sync.held[&s].refusals, 1, "counted from one again");
    assert!(r.waits() > QUOTA_WAIT - MIN);
    assert_eq!(checkpoints(&r.round().await, s), [2]);
}

/// A held stream's checkpoint the link took with it (never answered) goes
/// again after the reconnect, not only at the next refusal.
#[tokio::test]
async fn a_held_checkpoint_lost_with_the_link_goes_again_after_a_reconnect() {
    let (mut r, _) = Rig::refused(3).await;
    let s = r.stream();
    r.sync.round().await;
    assert_eq!(checkpoints(&r.drain(), s), [2], "sent, and lost");
    assert_eq!(writes(&r.reconnect().await, s), 0, "the append still waits");
    assert_eq!(checkpoints(&r.round().await, s), [2], "the checkpoint again");
    assert_eq!(r.session().manifest_upto, Some(2));
    assert!(r.sync.quota_waiting(&s));
}

/// The hub says the account's storage is full (it does after every write it
/// refuses for that quota): a held stream is not checkpointed — the hub would
/// refuse its new pages too — until the hub says there is room.
#[tokio::test]
async fn a_held_stream_is_not_checkpointed_while_the_storage_is_full() {
    let (mut r, _) = Rig::refused(3).await;
    let s = r.stream();
    r.plan(2_000_000, 1_000_000).await;
    for _ in 0..3 {
        assert_eq!(writes(&r.round().await, s), 0);
    }
    r.plan(500_000, 1_000_000).await;
    assert_eq!(checkpoints(&r.round().await, s), [2]);
}
