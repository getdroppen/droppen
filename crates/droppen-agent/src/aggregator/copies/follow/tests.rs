use std::collections::HashMap;
use std::pin::Pin;
use std::sync::{Arc, Mutex, RwLock};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::get;
use axum::Router;
use droppen_client::HubUrl;
use droppen_proto::frame::Frame;
use droppen_proto::record::{Compression, LogWriter, SealedRecord, SignedHead, StreamHead, StreamId, FMT_FEED_V1, FMT_INDEX_V1, FMT_STATUS_V1};
use droppen_proto::stream::{index_stream, page_hash, seal_page, status_stream, Manifest, MAX_PAGE_LEN};
use ed25519_dalek::SigningKey;
use futures_util::{Sink, Stream};
use rand::rngs::OsRng;
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot, Notify};
use tokio_tungstenite::tungstenite::Message;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use super::*;
use crate::aggregator::live::Outbox;

const MK: [u8; 32] = [0x22; 32];
const HOST: &str = "m-2";

fn signing_key(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

fn want_for(kind: Kind, name: &str) -> Want {
    let stream = match kind {
        Kind::Index => index_stream(&MK),
        Kind::Status => status_stream(&MK),
        Kind::Session => droppen_proto::record::stream_id(&MK, "claude", name).unwrap(),
    };
    Want {
        host: HOST.into(),
        kind,
        name: name.into(),
        epoch: 0,
        stream,
    }
}

fn dummy_pages() -> PageSource {
    PageSource {
        http: droppen_base::outbound::plain_client(None).expect("http client"),
        hub: HubUrl::parse("http://127.0.0.1:1").unwrap(),
        token: Arc::new(RwLock::new(Zeroizing::new("tok".into()))),
    }
}

fn make_live(machine_key: [u8; 32]) -> Arc<LiveCopies> {
    let live = LiveCopies::new();
    live.set_hosts(&[HOST.to_string()]);
    live.set_signers(&[(HOST.to_string(), machine_key)]);
    live
}

struct TaskOpts {
    retired: Vec<[u8; 32]>,
    start: Start,
    pages: PageSource,
}

impl Default for TaskOpts {
    fn default() -> Self {
        Self {
            retired: Vec::new(),
            start: Start::Fresh { floor: None },
            pages: dummy_pages(),
        }
    }
}

fn make_task(want: Want, machine_key: [u8; 32], opts: TaskOpts, link: Arc<Link>, tx: mpsc::UnboundedSender<Report>, live: Arc<LiveCopies>) -> Task {
    Task {
        want,
        machine_key,
        retired: opts.retired,
        keys: Keys(vec![(0, MK)]),
        start: opts.start,
        link,
        pages: opts.pages,
        tx,
        live,
    }
}

/// Complete, comparable snapshot of one `(signer, Update)` emitted by `follow_stream`.
#[derive(Debug, PartialEq, Eq)]
enum ObservedUpdate {
    State {
        signer: [u8; 32],
        stream: StreamId,
        head_seq: Option<u64>,
        head_time_ms: Option<u64>,
        head_key: Option<[u8; 32]>,
        at_ms: Option<u64>,
        state: Value,
        index_rows: Option<Vec<String>>,
    },
    Missing {
        signer: [u8; 32],
        stream: StreamId,
    },
    Failed {
        signer: [u8; 32],
        stream: StreamId,
        error: String,
        unauthorized: bool,
    },
    TooLarge {
        signer: [u8; 32],
        stream: StreamId,
    },
    Fresh {
        signer: [u8; 32],
        stream: StreamId,
        head_seq: u64,
        head_time_ms: u64,
        at_ms: Option<u64>,
    },
}

fn observe(report: Report) -> ObservedUpdate {
    let (signer, update) = report;
    match update {
        Update::State(copied) => ObservedUpdate::State {
            signer,
            stream: copied.want.stream,
            head_seq: copied.head.as_ref().map(|h| h.head.next_seq),
            head_time_ms: copied.head.as_ref().map(|h| h.head.time_ms),
            head_key: copied.head_key,
            at_ms: copied.at_ms,
            state: serde_json::from_str(&copied.state).expect("copied state json"),
            index_rows: copied.index.map(|idx| idx.rows.into_keys().collect()),
        },
        Update::Missing { want } => ObservedUpdate::Missing { signer, stream: want.stream },
        Update::Failed { want, error, unauthorized } => ObservedUpdate::Failed {
            signer,
            stream: want.stream,
            error,
            unauthorized,
        },
        Update::TooLarge { want } => ObservedUpdate::TooLarge { signer, stream: want.stream },
        Update::Fresh { want, head, at_ms } => ObservedUpdate::Fresh {
            signer,
            stream: want.stream,
            head_seq: head.head.next_seq,
            head_time_ms: head.head.time_ms,
            at_ms,
        },
    }
}

fn drain_updates(rx: &mut mpsc::UnboundedReceiver<Report>) -> Vec<ObservedUpdate> {
    let mut out = Vec::new();
    while let Ok(report) = rx.try_recv() {
        out.push(observe(report));
    }
    out
}

async fn recv_update(rx: &mut mpsc::UnboundedReceiver<Report>) -> ObservedUpdate {
    tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("timed out waiting for update")
        .map(observe)
        .expect("update channel closed")
}

fn drain_gateway(rx: &mut mpsc::Receiver<String>) -> Vec<Value> {
    let mut out = Vec::new();
    while let Ok(raw) = rx.try_recv() {
        out.push(serde_json::from_str(&raw).expect("gateway frame json"));
    }
    out
}

async fn recv_gateway(rx: &mut mpsc::Receiver<String>) -> Value {
    let raw = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("timed out waiting for gateway frame")
        .expect("gateway outbox closed");
    serde_json::from_str(&raw).expect("gateway frame json")
}

/// In-memory `Sink<Message>` backing a test [`Link`].
struct ChannelSink {
    tx: mpsc::UnboundedSender<Message>,
    fail: bool,
}

impl Sink<Message> for ChannelSink {
    type Error = ();

    fn poll_ready(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        if self.fail {
            Poll::Ready(Err(()))
        } else {
            Poll::Ready(Ok(()))
        }
    }

    fn start_send(self: Pin<&mut Self>, item: Message) -> Result<(), Self::Error> {
        if self.fail {
            return Err(());
        }
        self.tx.send(item).map_err(|_| ())
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }
}

/// In-memory `Stream` backing a test [`Link`].
struct ChannelStream {
    rx: mpsc::UnboundedReceiver<Message>,
}

impl Stream for ChannelStream {
    type Item = Result<Message, tokio_tungstenite::tungstenite::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match self.rx.poll_recv(cx) {
            Poll::Ready(Some(msg)) => Poll::Ready(Some(Ok(msg))),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

/// Hub side of an in-memory [`Link`].
struct FakeHub {
    inbound: Option<mpsc::UnboundedSender<Message>>,
    outbound: mpsc::UnboundedReceiver<Message>,
}

impl FakeHub {
    fn new() -> (Arc<Link>, Self) {
        let (in_tx, in_rx) = mpsc::unbounded_channel();
        let (out_tx, out_rx) = mpsc::unbounded_channel();
        let link = Link::spawn(ChannelSink { tx: out_tx, fail: false }, ChannelStream { rx: in_rx }, "/v1/client");
        (
            Arc::new(link),
            Self {
                inbound: Some(in_tx),
                outbound: out_rx,
            },
        )
    }

    async fn with_closed_outbound() -> (Arc<Link>, Self) {
        let (in_tx, in_rx) = mpsc::unbounded_channel();
        let (out_tx, out_rx) = mpsc::unbounded_channel();
        let link = Link::spawn(ChannelSink { tx: out_tx, fail: true }, ChannelStream { rx: in_rx }, "/v1/client");
        // Wait until the link's writer task exits on its initial ping failure so `link.send` fails.
        while link.send(Frame::Ping { nonce: 0 }).is_ok() {
            tokio::task::yield_now().await;
        }
        (
            Arc::new(link),
            Self {
                inbound: Some(in_tx),
                outbound: out_rx,
            },
        )
    }

    async fn recv_sub(&mut self) -> (u32, StreamId, u64) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let msg = tokio::time::timeout_at(deadline, self.outbound.recv())
                .await
                .expect("timed out waiting for Sub")
                .expect("outbound closed before Sub");
            if let Message::Binary(bytes) = msg {
                if let Ok(Frame::Sub { ch, stream, from_seq }) = Frame::decode(&bytes) {
                    return (ch, stream, from_seq);
                }
            }
        }
    }

    fn send_frame(&self, frame: Frame) {
        let encoded = frame.encode().expect("encode frame");
        self.inbound
            .as_ref()
            .expect("hub inbound open")
            .send(Message::Binary(encoded.into()))
            .expect("send frame");
    }

    fn send_control(&self, value: Value) {
        self.inbound
            .as_ref()
            .expect("hub inbound open")
            .send(Message::Text(value.to_string().into()))
            .expect("send control");
    }

    fn send_synced(&self, ch: u32, exists: bool) {
        self.send_control(json!({"t": "stream_synced", "ch": ch, "exists": exists}));
    }

    fn send_refused(&self, ch: u32, code: &str) {
        self.send_control(json!({"t": "stream_refused", "ch": ch, "code": code}));
    }

    fn close(&mut self) {
        self.inbound.take();
    }

    /// Wait for the writer task to forward any queued `StreamUnsub` control messages and return their channels.
    async fn collect_unsubs(&mut self) -> Vec<u32> {
        let mut unsubs = Vec::new();
        // Yield a few times so the link writer task drains `text_rx`.
        for _ in 0..8 {
            tokio::task::yield_now().await;
            while let Ok(msg) = self.outbound.try_recv() {
                if let Message::Text(text) = msg {
                    if let Ok(v) = serde_json::from_str::<Value>(text.as_str()) {
                        if v["t"] == "stream_unsub" {
                            unsubs.push(v["ch"].as_u64().unwrap() as u32);
                        }
                    }
                }
            }
        }
        unsubs
    }

    /// Probe whether `ch` was removed from `link`'s route table: a `stream_*` control message
    /// only reaches `link.next_control` once `link.release(ch)` has removed its route.
    async fn assert_channel_released(&self, link: &Link, ch: u32) {
        let probe = json!({"t": "stream_synced", "ch": ch, "exists": false});
        self.send_control(probe.clone());
        let got = link.next_control(Duration::from_secs(2)).await;
        assert_eq!(got, Some(probe), "channel {ch} was not released from link routes");
    }
}

/// Machine-side writer producing signed records, heads, and sealed pages for tests.
struct TestWriter {
    signer: SigningKey,
    stream: StreamId,
    writer: LogWriter,
}

impl TestWriter {
    fn new(signer: SigningKey, stream: StreamId) -> Self {
        Self {
            signer,
            stream,
            writer: LogWriter::new(&MK, 0, stream, 0, [0; 32]),
        }
    }

    fn append(&mut self, fmt: u16, body: &[u8]) -> SealedRecord {
        self.writer.append(fmt, body, Compression::None, &mut OsRng).unwrap()
    }

    fn append_feed(&mut self, from_index: usize, items: Value) -> SealedRecord {
        let len = items.as_array().map_or(0, Vec::len);
        let body = json!({
            "fromIndex": from_index,
            "items": items,
            "endIndex": from_index + len,
        })
        .to_string();
        self.append(FMT_FEED_V1, body.as_bytes())
    }

    fn append_index(&mut self, id: &str, as_of: u64) -> SealedRecord {
        let body = json!({
            "upserts": [{"source": "claude", "id": id}],
            "removed": [],
            "asOf": as_of,
        })
        .to_string();
        self.append(FMT_INDEX_V1, body.as_bytes())
    }

    fn append_status(&mut self, as_of: u64, name: &str) -> SealedRecord {
        let body = json!({
            "asOf": as_of,
            "displayName": name,
        })
        .to_string();
        self.append(FMT_STATUS_V1, body.as_bytes())
    }

    fn head(&self, time_ms: u64) -> SignedHead {
        self.writer.head(&self.signer, time_ms)
    }

    fn head_signed_by(&self, key: &SigningKey, time_ms: u64) -> SignedHead {
        self.writer.head(key, time_ms)
    }

    fn seal_page(&self, fmt: u16, body: &[u8]) -> Vec<u8> {
        let stream_key = droppen_proto::record::stream_key(&MK, &self.stream);
        seal_page(&stream_key, &self.stream, 0, fmt, body, Compression::None, &mut OsRng)
            .unwrap()
            .encode()
    }

    fn manifest(&self, time_ms: u64, pages: Vec<[u8; 32]>) -> Manifest {
        Manifest::sign(self.head(time_ms), pages, &self.signer).unwrap()
    }
}

/// Programmable HTTP page reply for checkpoint tests.
enum PageReply {
    Bytes(Vec<u8>),
    Status(StatusCode),
    Delayed {
        started: Arc<Notify>,
        gate: oneshot::Receiver<PageReply>,
    },
    NotifyAndBytes {
        served: Arc<Notify>,
        bytes: Vec<u8>,
    },
}

struct PageServerState {
    replies: Mutex<HashMap<String, PageReply>>,
}

async fn serve_page(Path((_stream, hash)): Path<(String, String)>, State(state): State<Arc<PageServerState>>) -> impl IntoResponse {
    let reply = state.replies.lock().unwrap().remove(&hash);
    resolve_reply(reply).await
}

async fn resolve_reply(mut reply: Option<PageReply>) -> axum::response::Response {
    loop {
        match reply {
            Some(PageReply::Bytes(bytes)) => return (StatusCode::OK, bytes).into_response(),
            Some(PageReply::Status(code)) => return code.into_response(),
            Some(PageReply::NotifyAndBytes { served, bytes }) => {
                served.notify_one();
                return (StatusCode::OK, bytes).into_response();
            }
            Some(PageReply::Delayed { started, gate }) => {
                started.notify_one();
                reply = gate.await.ok();
            }
            None => return StatusCode::NOT_FOUND.into_response(),
        }
    }
}

async fn spawn_page_server(replies: HashMap<[u8; 32], PageReply>) -> (PageSource, tokio::task::JoinHandle<()>) {
    let map = replies.into_iter().map(|(h, r)| (droppen_client::hex(&h), r)).collect();
    let state = Arc::new(PageServerState { replies: Mutex::new(map) });
    let app = Router::new()
        .route("/v1/streams/{stream}/pages/{hash}", get(serve_page))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let source = PageSource {
        http: droppen_base::outbound::plain_client(None).expect("http client"),
        hub: HubUrl::parse(&format!("http://{addr}")).unwrap(),
        token: Arc::new(RwLock::new(Zeroizing::new("test-token".into()))),
    };
    (source, server)
}

#[tokio::test]
async fn sub_send_failure_releases_channel_without_unsub_or_updates() {
    let signer = signing_key(1);
    let machine_key = signer.verifying_key().to_bytes();
    let want = want_for(Kind::Status, "");
    let live = make_live(machine_key);
    let (out, mut gw_rx) = Outbox::new(16, 1 << 20);
    let _sub = live.subscribe(Key::new(HOST, Kind::Status, ""), 1, &out, None, true).unwrap();

    let (link, mut hub) = FakeHub::with_closed_outbound().await;
    let (tx, mut rx) = mpsc::unbounded_channel();
    let stop = CancellationToken::new();

    follow_stream(make_task(want, machine_key, TaskOpts::default(), link.clone(), tx, live.clone()), stop).await;

    assert_eq!(drain_updates(&mut rx), vec![]);
    assert_eq!(hub.collect_unsubs().await, Vec::<u32>::new());
    assert_eq!(drain_gateway(&mut gw_rx), Vec::<Value>::new());
    assert_eq!(live.held(), 0);
    hub.assert_channel_released(&link, 1).await;
}

#[tokio::test]
async fn resume_from_stored_cursor_and_fallback_when_unverified() {
    let old = signing_key(10);
    let new = signing_key(11);
    let (old_key, new_key) = (old.verifying_key().to_bytes(), new.verifying_key().to_bytes());
    let want = want_for(Kind::Session, "s-resume");

    let mut writer = TestWriter::new(old.clone(), want.stream);
    let _ = writer.append_feed(0, json!([{"text": "one"}]));
    let _ = writer.append_feed(1, json!([{"text": "two"}]));
    let cursor = writer.head(10_000);
    let mut restored_fold = Fold::empty(Kind::Session);
    restored_fold
        .apply(&(
            FMT_FEED_V1,
            br#"{"fromIndex":0,"items":[{"text": "one"},{"text": "two"}],"endIndex":2}"#.to_vec(),
        ))
        .unwrap();
    let saved_state = restored_fold.to_json();

    // Case A: valid stored cursor signed by a retired key resumes from cursor.next_seq and keeps head_key.
    {
        let live = make_live(new_key);
        let (out, mut gw_rx) = Outbox::new(16, 1 << 20);
        let _gw = live.subscribe(Key::new(HOST, Kind::Session, "s-resume"), 1, &out, None, true).unwrap();
        let (link, mut hub) = FakeHub::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let stop = CancellationToken::new();

        let task = tokio::spawn(follow_stream(
            make_task(
                want.clone(),
                new_key,
                TaskOpts {
                    retired: vec![old_key],
                    start: Start::Resume {
                        head: cursor.clone(),
                        state: saved_state.clone(),
                        head_key: old_key,
                    },
                    ..TaskOpts::default()
                },
                link.clone(),
                tx,
                live.clone(),
            ),
            stop.clone(),
        ));

        let (ch, stream, from_seq) = hub.recv_sub().await;
        assert_eq!((stream, from_seq), (want.stream, 2));

        hub.send_synced(ch, true);
        let u1 = recv_update(&mut rx).await;
        assert_eq!(
            u1,
            ObservedUpdate::State {
                signer: new_key,
                stream: want.stream,
                head_seq: Some(2),
                head_time_ms: Some(10_000),
                head_key: Some(old_key),
                at_ms: Some(10_000),
                state: serde_json::from_str(&saved_state).unwrap(),
                index_rows: None,
            }
        );
        let gw1 = recv_gateway(&mut gw_rx).await;
        assert_eq!(gw1["t"], "copy");
        assert_eq!(gw1["reset"], true);
        assert_eq!(gw1["headSeq"], 2);
        assert_eq!(gw1["headTimeMs"], 10_000);
        assert_eq!(gw1["bodies"][0]["items"], json!([{"text": "one"}, {"text": "two"}]));

        // Subsequent record signed by the new key delivers immediately to gateway.
        let rec2 = writer.append_feed(2, json!([{"text": "three"}]));
        let h3 = writer.head_signed_by(&new, 20_000);
        hub.send_frame(Frame::Recs {
            ch,
            stream: want.stream,
            records: vec![rec2],
        });
        hub.send_frame(Frame::Head { ch, head: h3.encode() });
        let gw2 = recv_gateway(&mut gw_rx).await;
        assert_eq!(gw2["headSeq"], 3);
        assert_eq!(gw2["headTimeMs"], 20_000);
        assert_eq!(gw2["bodies"][0]["items"], json!([{"text": "three"}]));

        stop.cancel();
        task.await.unwrap();
        assert_eq!(drain_updates(&mut rx), vec![]);
        assert_eq!(hub.collect_unsubs().await, vec![ch]);
        hub.assert_channel_released(&link, ch).await;
    }

    // Case B: stored cursor recorded under the wrong key falls back to fresh from_seq=0 with NO floor.
    {
        let live = make_live(new_key);
        let (link, mut hub) = FakeHub::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let stop = CancellationToken::new();

        let task = tokio::spawn(follow_stream(
            make_task(
                want.clone(),
                new_key,
                TaskOpts {
                    retired: vec![old_key],
                    start: Start::Resume {
                        head: cursor.clone(),
                        state: saved_state.clone(),
                        head_key: new_key, // wrong: signed by old_key
                    },
                    ..TaskOpts::default()
                },
                link.clone(),
                tx,
                live.clone(),
            ),
            stop.clone(),
        ));

        let (ch, stream, from_seq) = hub.recv_sub().await;
        assert_eq!((stream, from_seq), (want.stream, 0));

        // Even an older head (time_ms < cursor.time_ms, seq < cursor.next_seq) succeeds because no floor was set.
        let mut fresh_writer = TestWriter::new(new.clone(), want.stream);
        let rec0 = fresh_writer.append_feed(0, json!([{"text": "fresh"}]));
        let h1 = fresh_writer.head(500);
        hub.send_frame(Frame::Recs {
            ch,
            stream: want.stream,
            records: vec![rec0],
        });
        hub.send_frame(Frame::Head { ch, head: h1.encode() });
        hub.send_synced(ch, true);

        let u1 = recv_update(&mut rx).await;
        assert_eq!(
            u1,
            ObservedUpdate::State {
                signer: new_key,
                stream: want.stream,
                head_seq: Some(1),
                head_time_ms: Some(500),
                head_key: Some(new_key),
                at_ms: Some(500),
                state: json!({
                    "started": true,
                    "start": 0,
                    "end": 1,
                    "items": [{"text": "fresh"}],
                    "base": null,
                    "before": null,
                    "fp": null,
                    "prefixFp": null
                }),
                index_rows: None,
            }
        );

        stop.cancel();
        task.await.unwrap();
        assert_eq!(drain_updates(&mut rx), vec![]);
        assert_eq!(hub.collect_unsubs().await, vec![ch]);
        hub.assert_channel_released(&link, ch).await;
    }

    // Case C: valid cursor head with corrupt state JSON restarts from 0 WITH floor enforced.
    {
        let live = make_live(new_key);
        let (link, mut hub) = FakeHub::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let stop = CancellationToken::new();

        let task = tokio::spawn(follow_stream(
            make_task(
                want.clone(),
                new_key,
                TaskOpts {
                    retired: vec![old_key],
                    start: Start::Resume {
                        head: cursor.clone(),
                        state: "not-valid-json".into(),
                        head_key: old_key,
                    },
                    ..TaskOpts::default()
                },
                link.clone(),
                tx,
                live.clone(),
            ),
            stop,
        ));

        let (ch, _, from_seq) = hub.recv_sub().await;
        assert_eq!(from_seq, 0);

        let mut fresh_writer = TestWriter::new(new.clone(), want.stream);
        let rec0 = fresh_writer.append_feed(0, json!([{"text": "older"}]));
        let h1 = fresh_writer.head(500);
        hub.send_frame(Frame::Recs {
            ch,
            stream: want.stream,
            records: vec![rec0],
        });
        hub.send_frame(Frame::Head { ch, head: h1.encode() });
        hub.send_synced(ch, true);

        task.await.unwrap();
        assert_eq!(
            drain_updates(&mut rx),
            vec![ObservedUpdate::Failed {
                signer: new_key,
                stream: want.stream,
                error: "the hub's newest is behind the copy (seq 2): withheld or rolled back, refused".into(),
                unauthorized: false,
            }]
        );
        assert_eq!(live.held(), 0);
        assert_eq!(hub.collect_unsubs().await, vec![ch]);
        hub.assert_channel_released(&link, ch).await;
    }

    // Case D: Start::Fresh with an explicit floor enforces the floor on Synced.
    {
        let live = make_live(new_key);
        let (link, mut hub) = FakeHub::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let stop = CancellationToken::new();

        let task = tokio::spawn(follow_stream(
            make_task(
                want.clone(),
                new_key,
                TaskOpts {
                    start: Start::Fresh {
                        floor: Some(Floor { next_seq: 5, time_ms: 9_000 }),
                    },
                    ..TaskOpts::default()
                },
                link.clone(),
                tx,
                live.clone(),
            ),
            stop,
        ));

        let (ch, _, from_seq) = hub.recv_sub().await;
        assert_eq!(from_seq, 0);
        hub.send_synced(ch, true);
        task.await.unwrap();
        assert_eq!(
            drain_updates(&mut rx),
            vec![ObservedUpdate::Failed {
                signer: new_key,
                stream: want.stream,
                error: "the hub's newest is behind the copy (seq 5): withheld or rolled back, refused".into(),
                unauthorized: false,
            }]
        );
        assert_eq!(hub.collect_unsubs().await, vec![ch]);
        hub.assert_channel_released(&link, ch).await;
    }
}

#[tokio::test]
async fn frame_refused_broken_and_channel_closed() {
    let signer = signing_key(2);
    let machine_key = signer.verifying_key().to_bytes();
    let want = want_for(Kind::Status, "");

    // Refused: prefixed with "refused: " and unauthorized=false.
    {
        let live = make_live(machine_key);
        let (link, mut hub) = FakeHub::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(follow_stream(
            make_task(want.clone(), machine_key, TaskOpts::default(), link.clone(), tx, live.clone()),
            CancellationToken::new(),
        ));
        let (ch, _, _) = hub.recv_sub().await;
        hub.send_refused(ch, "limit");
        task.await.unwrap();
        assert_eq!(
            drain_updates(&mut rx),
            vec![ObservedUpdate::Failed {
                signer: machine_key,
                stream: want.stream,
                error: "refused: limit".into(),
                unauthorized: false,
            }]
        );
        assert_eq!(live.held(), 0);
        assert_eq!(hub.collect_unsubs().await, vec![ch]);
        hub.assert_channel_released(&link, ch).await;
    }

    // Broken: raw FollowError::Broken text preserved verbatim, unauthorized=false.
    {
        let live = make_live(machine_key);
        let (link, mut hub) = FakeHub::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(follow_stream(
            make_task(want.clone(), machine_key, TaskOpts::default(), link.clone(), tx, live.clone()),
            CancellationToken::new(),
        ));
        let (ch, _, _) = hub.recv_sub().await;
        // Send a head covering nothing with a forged signature so FollowError::Broken fires cleanly.
        let mut writer = TestWriter::new(signer.clone(), want.stream);
        let mut rec = writer.append_status(1, "box");
        rec.ct[0] ^= 0xff;
        hub.send_frame(Frame::Recs {
            ch,
            stream: want.stream,
            records: vec![rec],
        });
        task.await.unwrap();
        let updates = drain_updates(&mut rx);
        assert_eq!(updates.len(), 1);
        match &updates[0] {
            ObservedUpdate::Failed {
                signer: got_signer,
                stream,
                error,
                unauthorized,
            } => {
                assert_eq!((*got_signer, *stream, *unauthorized), (machine_key, want.stream, false));
                assert!(error.starts_with("record 0: "), "expected raw Broken error, got: {error}");
                assert!(!error.starts_with("refused: "));
            }
            other => panic!("expected Failed, got {other:?}"),
        }
        assert_eq!(live.held(), 0);
        assert_eq!(hub.collect_unsubs().await, vec![ch]);
        hub.assert_channel_released(&link, ch).await;
    }

    // Channel closed: exits cleanly with no Failure update and sends StreamUnsub.
    {
        let live = make_live(machine_key);
        let (link, mut hub) = FakeHub::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(follow_stream(
            make_task(want.clone(), machine_key, TaskOpts::default(), link.clone(), tx, live.clone()),
            CancellationToken::new(),
        ));
        let (ch, _, _) = hub.recv_sub().await;
        hub.close();
        task.await.unwrap();
        assert_eq!(drain_updates(&mut rx), vec![]);
        assert_eq!(live.held(), 0);
        assert_eq!(hub.collect_unsubs().await, vec![ch]);
    }
}

#[tokio::test]
async fn checkpoint_assembles_out_of_order_pages_in_manifest_order() {
    let signer = signing_key(3);
    let machine_key = signer.verifying_key().to_bytes();
    let want = want_for(Kind::Session, "s-pages");
    let mut writer = TestWriter::new(signer.clone(), want.stream);
    let _ = writer.append_feed(0, json!([{"text": "a"}]));
    let _ = writer.append_feed(1, json!([{"text": "b"}]));
    let _ = writer.append_feed(2, json!([{"text": "c"}]));

    // Three sequential feed pages: applying page 1 or page 2 before page 0 fails FeedCopy::apply.
    let p0 = writer.seal_page(FMT_FEED_V1, br#"{"fromIndex":0,"items":[{"text": "a"}],"endIndex":1}"#);
    let p1 = writer.seal_page(FMT_FEED_V1, br#"{"fromIndex":1,"items":[{"text": "b"}],"endIndex":2}"#);
    let p2 = writer.seal_page(FMT_FEED_V1, br#"{"fromIndex":2,"items":[{"text": "c"}],"endIndex":3}"#);
    let (h0, h1, h2) = (page_hash(&p0), page_hash(&p1), page_hash(&p2));
    let manifest = writer.manifest(33_000, vec![h0, h1, h2]);

    let p0_started = Arc::new(Notify::new());
    let p1_served = Arc::new(Notify::new());
    let p2_served = Arc::new(Notify::new());
    let (p0_tx, p0_rx) = oneshot::channel();

    let mut replies = HashMap::new();
    replies.insert(
        h0,
        PageReply::Delayed {
            started: p0_started.clone(),
            gate: p0_rx,
        },
    );
    replies.insert(
        h1,
        PageReply::NotifyAndBytes {
            served: p1_served.clone(),
            bytes: p1,
        },
    );
    replies.insert(
        h2,
        PageReply::NotifyAndBytes {
            served: p2_served.clone(),
            bytes: p2,
        },
    );
    let (pages, server) = spawn_page_server(replies).await;

    let live = make_live(machine_key);
    let (out, mut gw_rx) = Outbox::new(16, 1 << 20);
    let _gw = live.subscribe(Key::new(HOST, Kind::Session, "s-pages"), 1, &out, None, true).unwrap();
    let (link, mut hub) = FakeHub::new();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let stop = CancellationToken::new();

    let task = tokio::spawn(follow_stream(
        make_task(
            want.clone(),
            machine_key,
            TaskOpts {
                pages,
                ..TaskOpts::default()
            },
            link.clone(),
            tx,
            live.clone(),
        ),
        stop.clone(),
    ));
    let (ch, _, _) = hub.recv_sub().await;
    hub.send_frame(Frame::Checkpoint {
        ch,
        stream: want.stream,
        upto_seq: 3,
        manifest: manifest.encode(),
    });
    hub.send_synced(ch, true);

    // Wait until page 1 and page 2 finish over HTTP BEFORE releasing page 0.
    tokio::time::timeout(Duration::from_secs(5), p0_started.notified()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), p1_served.notified()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), p2_served.notified()).await.unwrap();
    p0_tx.send(PageReply::Bytes(p0)).ok().unwrap();

    let u1 = recv_update(&mut rx).await;
    assert_eq!(
        u1,
        ObservedUpdate::State {
            signer: machine_key,
            stream: want.stream,
            head_seq: Some(3),
            head_time_ms: Some(33_000),
            head_key: Some(machine_key),
            at_ms: Some(33_000),
            state: json!({
                "started": true,
                "start": 0,
                "end": 3,
                "items": [{"text": "a"}, {"text": "b"}, {"text": "c"}],
                "base": null,
                "before": null,
                "fp": null,
                "prefixFp": null
            }),
            index_rows: None,
        }
    );
    let gw1 = recv_gateway(&mut gw_rx).await;
    assert_eq!(gw1["reset"], true);
    assert_eq!(gw1["headSeq"], 3);
    assert_eq!(gw1["headTimeMs"], 33_000);
    assert_eq!(gw1["bodies"][0]["items"], json!([{"text": "a"}, {"text": "b"}, {"text": "c"}]));

    stop.cancel();
    task.await.unwrap();
    server.abort();
    assert_eq!(drain_updates(&mut rx), vec![]);
    assert_eq!(hub.collect_unsubs().await, vec![ch]);
    hub.assert_channel_released(&link, ch).await;
}

#[tokio::test]
async fn checkpoint_stopped_mid_fetch_emits_nothing_and_unsubs() {
    let signer = signing_key(4);
    let machine_key = signer.verifying_key().to_bytes();
    let want = want_for(Kind::Session, "s-stop-fetch");
    let mut writer = TestWriter::new(signer.clone(), want.stream);
    let _ = writer.append_feed(0, json!([{"text": "a"}]));

    let p0 = writer.seal_page(FMT_FEED_V1, br#"{"fromIndex":0,"items":[{"text": "a"}],"endIndex":1}"#);
    let p1 = writer.seal_page(FMT_FEED_V1, br#"{"fromIndex":1,"items":[{"text": "b"}],"endIndex":2}"#);
    let (h0, h1) = (page_hash(&p0), page_hash(&p1));
    let manifest = writer.manifest(44_000, vec![h0, h1]);

    let p0_served = Arc::new(Notify::new());
    let p1_started = Arc::new(Notify::new());
    let (_p1_tx, p1_rx) = oneshot::channel::<PageReply>();

    let mut replies = HashMap::new();
    replies.insert(
        h0,
        PageReply::NotifyAndBytes {
            served: p0_served.clone(),
            bytes: p0,
        },
    );
    replies.insert(
        h1,
        PageReply::Delayed {
            started: p1_started.clone(),
            gate: p1_rx,
        },
    );
    let (pages, server) = spawn_page_server(replies).await;

    let live = make_live(machine_key);
    let (out, mut gw_rx) = Outbox::new(16, 1 << 20);
    let _gw = live
        .subscribe(Key::new(HOST, Kind::Session, "s-stop-fetch"), 1, &out, None, true)
        .unwrap();
    let (link, mut hub) = FakeHub::new();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let stop = CancellationToken::new();

    let task = tokio::spawn(follow_stream(
        make_task(
            want.clone(),
            machine_key,
            TaskOpts {
                pages,
                ..TaskOpts::default()
            },
            link.clone(),
            tx,
            live.clone(),
        ),
        stop.clone(),
    ));
    let (ch, _, _) = hub.recv_sub().await;
    hub.send_frame(Frame::Checkpoint {
        ch,
        stream: want.stream,
        upto_seq: 1,
        manifest: manifest.encode(),
    });

    tokio::time::timeout(Duration::from_secs(5), p0_served.notified()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), p1_started.notified()).await.unwrap();
    stop.cancel();

    tokio::time::timeout(Duration::from_secs(5), task).await.unwrap().unwrap();
    server.abort();
    assert_eq!(drain_updates(&mut rx), vec![]);
    assert_eq!(drain_gateway(&mut gw_rx), Vec::<Value>::new());
    assert_eq!(live.held(), 0);
    assert_eq!(hub.collect_unsubs().await, vec![ch]);
    hub.assert_channel_released(&link, ch).await;
}

#[tokio::test]
async fn checkpoint_session_size_cap_checked_per_page_and_only_for_sessions() {
    let signer = signing_key(5);
    let machine_key = signer.verifying_key().to_bytes();
    // 137 full-sized pages exceed MAX_SESSION_BYTES (8 MiB): 137 * 61_476 = 8_422_212.
    let pages_over_cap = (MAX_SESSION_BYTES / MAX_PAGE_LEN) + 1;
    assert!(pages_over_cap * MAX_PAGE_LEN > MAX_SESSION_BYTES);

    // Part A: Kind::Session stops right after crossing MAX_SESSION_BYTES without waiting for the blocked tail page.
    {
        let want = want_for(Kind::Session, "s-huge-cp");
        let mut writer = TestWriter::new(signer.clone(), want.stream);
        let _ = writer.append_feed(0, json!([{"text": "x"}]));

        let mut hashes = Vec::with_capacity(pages_over_cap + 1);
        let mut replies = HashMap::new();
        for i in 0..pages_over_cap {
            let mut raw = vec![0u8; MAX_PAGE_LEN];
            raw[0..4].copy_from_slice(&(i as u32).to_le_bytes());
            let hash = page_hash(&raw);
            hashes.push(hash);
            replies.insert(hash, PageReply::Bytes(raw));
        }
        // Final page blocks forever: proves the cap is checked after each page, not after all pages finish.
        let tail_hash = page_hash(b"tail-never-returns");
        hashes.push(tail_hash);
        let (_tail_tx, tail_rx) = oneshot::channel::<PageReply>();
        replies.insert(
            tail_hash,
            PageReply::Delayed {
                started: Arc::new(Notify::new()),
                gate: tail_rx,
            },
        );
        let manifest = writer.manifest(50_000, hashes);
        let (pages, server) = spawn_page_server(replies).await;

        let live = make_live(machine_key);
        let (out, mut gw_rx) = Outbox::new(16, 1 << 20);
        let _gw = live.subscribe(Key::new(HOST, Kind::Session, "s-huge-cp"), 1, &out, None, true).unwrap();
        let (link, mut hub) = FakeHub::new();
        let (tx, mut rx) = mpsc::unbounded_channel();

        let task = tokio::spawn(follow_stream(
            make_task(
                want.clone(),
                machine_key,
                TaskOpts {
                    pages,
                    ..TaskOpts::default()
                },
                link.clone(),
                tx,
                live.clone(),
            ),
            CancellationToken::new(),
        ));
        let (ch, _, _) = hub.recv_sub().await;
        hub.send_frame(Frame::Checkpoint {
            ch,
            stream: want.stream,
            upto_seq: 1,
            manifest: manifest.encode(),
        });

        tokio::time::timeout(Duration::from_secs(10), task).await.unwrap().unwrap();
        server.abort();
        assert_eq!(
            drain_updates(&mut rx),
            vec![ObservedUpdate::TooLarge {
                signer: machine_key,
                stream: want.stream,
            }]
        );
        let gw_frames = drain_gateway(&mut gw_rx);
        assert_eq!(gw_frames.len(), 1);
        assert_eq!(
            (gw_frames[0]["t"].as_str(), gw_frames[0]["code"].as_str()),
            (Some("copy_error"), Some("too_large"))
        );
        assert_eq!(out.take_ended(), vec![1]);
        assert_eq!(live.held(), 0);
        assert_eq!(hub.collect_unsubs().await, vec![ch]);
        hub.assert_channel_released(&link, ch).await;
    }

    // Part B: Kind::Index with > MAX_SESSION_BYTES of sealed pages is NOT rejected as TooLarge.
    {
        let want = want_for(Kind::Index, "");
        let mut writer = TestWriter::new(signer.clone(), want.stream);
        let _ = writer.append_index("s0", 1);

        let padding = " ".repeat(60_000);
        let mut hashes = Vec::with_capacity(pages_over_cap);
        let mut replies = HashMap::new();
        let mut total_bytes = 0usize;
        for i in 0..pages_over_cap {
            let body = format!(r#"{{"upserts":[],"removed":[],"asOf":{i}{padding}}}"#);
            let sealed = writer.seal_page(FMT_INDEX_V1, body.as_bytes());
            total_bytes += sealed.len();
            let hash = page_hash(&sealed);
            hashes.push(hash);
            replies.insert(hash, PageReply::Bytes(sealed));
        }
        assert!(total_bytes > MAX_SESSION_BYTES);
        let manifest = writer.manifest(51_000, hashes);
        let (pages, server) = spawn_page_server(replies).await;

        let live = make_live(machine_key);
        let (out, mut gw_rx) = Outbox::new(16, 1 << 20);
        let _gw = live.subscribe(Key::new(HOST, Kind::Index, ""), 1, &out, None, true).unwrap();
        let (link, mut hub) = FakeHub::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let stop = CancellationToken::new();

        let task = tokio::spawn(follow_stream(
            make_task(
                want.clone(),
                machine_key,
                TaskOpts {
                    pages,
                    ..TaskOpts::default()
                },
                link.clone(),
                tx,
                live.clone(),
            ),
            stop.clone(),
        ));
        let (ch, _, _) = hub.recv_sub().await;
        hub.send_frame(Frame::Checkpoint {
            ch,
            stream: want.stream,
            upto_seq: 1,
            manifest: manifest.encode(),
        });
        hub.send_synced(ch, true);

        let u1 = recv_update(&mut rx).await;
        assert_eq!(
            u1,
            ObservedUpdate::State {
                signer: machine_key,
                stream: want.stream,
                head_seq: Some(1),
                head_time_ms: Some(51_000),
                head_key: Some(machine_key),
                at_ms: Some(51_000),
                state: json!({"rows": {}, "asOf": pages_over_cap - 1}),
                index_rows: Some(vec![]),
            }
        );
        let gw1 = recv_gateway(&mut gw_rx).await;
        assert_eq!(gw1["t"], "copy");
        assert_eq!(gw1["headSeq"], 1);
        assert_eq!(live.held(), 1);

        stop.cancel();
        task.await.unwrap();
        server.abort();
        assert_eq!(drain_updates(&mut rx), vec![]);
        assert_eq!(hub.collect_unsubs().await, vec![ch]);
        hub.assert_channel_released(&link, ch).await;
    }
}

#[tokio::test]
async fn checkpoint_fetch_errors_mark_401_as_unauthorized_only() {
    let signer = signing_key(6);
    let machine_key = signer.verifying_key().to_bytes();
    let want = want_for(Kind::Status, "");

    for (status, expected_unauth, expected_err) in [
        (StatusCode::UNAUTHORIZED, true, "GET page: 401 Unauthorized"),
        (StatusCode::INTERNAL_SERVER_ERROR, false, "GET page: 500 Internal Server Error"),
        (StatusCode::FORBIDDEN, false, "GET page: 403 Forbidden"),
    ] {
        let mut writer = TestWriter::new(signer.clone(), want.stream);
        let _ = writer.append_status(1, "box");
        let h0 = page_hash(b"missing");
        let manifest = writer.manifest(60_000, vec![h0]);
        let mut replies = HashMap::new();
        replies.insert(h0, PageReply::Status(status));
        let (pages, server) = spawn_page_server(replies).await;

        let live = make_live(machine_key);
        let (link, mut hub) = FakeHub::new();
        let (tx, mut rx) = mpsc::unbounded_channel();

        let task = tokio::spawn(follow_stream(
            make_task(
                want.clone(),
                machine_key,
                TaskOpts {
                    pages,
                    ..TaskOpts::default()
                },
                link.clone(),
                tx,
                live.clone(),
            ),
            CancellationToken::new(),
        ));
        let (ch, _, _) = hub.recv_sub().await;
        hub.send_frame(Frame::Checkpoint {
            ch,
            stream: want.stream,
            upto_seq: 1,
            manifest: manifest.encode(),
        });

        task.await.unwrap();
        server.abort();
        assert_eq!(
            drain_updates(&mut rx),
            vec![ObservedUpdate::Failed {
                signer: machine_key,
                stream: want.stream,
                error: expected_err.into(),
                unauthorized: expected_unauth,
            }]
        );
        assert_eq!(live.held(), 0);
        assert_eq!(hub.collect_unsubs().await, vec![ch]);
        hub.assert_channel_released(&link, ch).await;
    }
}

#[tokio::test]
async fn checkpoint_bad_page_hash_and_checkpoint_decode_error() {
    let signer = signing_key(7);
    let machine_key = signer.verifying_key().to_bytes();
    let want = want_for(Kind::Status, "");

    // Part A: page hash mismatch caught by check_page.
    {
        let mut writer = TestWriter::new(signer.clone(), want.stream);
        let _ = writer.append_status(1, "box");
        let good = writer.seal_page(FMT_STATUS_V1, br#"{"asOf":1}"#);
        let hash = page_hash(&good);
        let mut bad = good;
        *bad.last_mut().unwrap() ^= 1;
        let manifest = writer.manifest(70_000, vec![hash]);

        let mut replies = HashMap::new();
        replies.insert(hash, PageReply::Bytes(bad));
        let (pages, server) = spawn_page_server(replies).await;

        let live = make_live(machine_key);
        let (link, mut hub) = FakeHub::new();
        let (tx, mut rx) = mpsc::unbounded_channel();

        let task = tokio::spawn(follow_stream(
            make_task(
                want.clone(),
                machine_key,
                TaskOpts {
                    pages,
                    ..TaskOpts::default()
                },
                link.clone(),
                tx,
                live.clone(),
            ),
            CancellationToken::new(),
        ));
        let (ch, _, _) = hub.recv_sub().await;
        hub.send_frame(Frame::Checkpoint {
            ch,
            stream: want.stream,
            upto_seq: 1,
            manifest: manifest.encode(),
        });

        task.await.unwrap();
        server.abort();
        assert_eq!(
            drain_updates(&mut rx),
            vec![ObservedUpdate::Failed {
                signer: machine_key,
                stream: want.stream,
                error: "a page that is not the one the manifest names".into(),
                unauthorized: false,
            }]
        );
        assert_eq!(hub.collect_unsubs().await, vec![ch]);
        hub.assert_channel_released(&link, ch).await;
    }

    // Part B: page hash matches manifest (check_page succeeds), then follower.checkpoint() rejects undecodable page.
    {
        let mut writer = TestWriter::new(signer.clone(), want.stream);
        let _ = writer.append_status(1, "box");
        let garbage = b"not-a-sealed-page".to_vec();
        let hash = page_hash(&garbage);
        let manifest = writer.manifest(71_000, vec![hash]);

        let mut replies = HashMap::new();
        replies.insert(hash, PageReply::Bytes(garbage));
        let (pages, server) = spawn_page_server(replies).await;

        let live = make_live(machine_key);
        let (link, mut hub) = FakeHub::new();
        let (tx, mut rx) = mpsc::unbounded_channel();

        let task = tokio::spawn(follow_stream(
            make_task(
                want.clone(),
                machine_key,
                TaskOpts {
                    pages,
                    ..TaskOpts::default()
                },
                link.clone(),
                tx,
                live.clone(),
            ),
            CancellationToken::new(),
        ));
        let (ch, _, _) = hub.recv_sub().await;
        hub.send_frame(Frame::Checkpoint {
            ch,
            stream: want.stream,
            upto_seq: 1,
            manifest: manifest.encode(),
        });

        task.await.unwrap();
        server.abort();
        let updates = drain_updates(&mut rx);
        assert_eq!(updates.len(), 1);
        match &updates[0] {
            ObservedUpdate::Failed {
                signer: got_signer,
                stream,
                error,
                unauthorized,
            } => {
                assert_eq!((*got_signer, *stream, *unauthorized), (machine_key, want.stream, false));
                assert!(!error.is_empty());
                assert_ne!(error, "a page that is not the one the manifest names");
            }
            other => panic!("expected Failed, got {other:?}"),
        }
        assert_eq!(hub.collect_unsubs().await, vec![ch]);
        hub.assert_channel_released(&link, ch).await;
    }
}

#[tokio::test(start_paused = true)]
async fn missing_then_synced_and_synced_too_large() {
    let signer = signing_key(8);
    let machine_key = signer.verifying_key().to_bytes();

    // Part A: Missing -> record + head -> Synced emits IndexCopy, updates slot stand, and publishes.
    {
        let want = want_for(Kind::Index, "");
        let live = make_live(machine_key);
        let (out, mut gw_rx) = Outbox::new(16, 1 << 20);
        let _gw = live.subscribe(Key::new(HOST, Kind::Index, ""), 1, &out, None, true).unwrap();
        let (link, mut hub) = FakeHub::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let stop = CancellationToken::new();

        let task = tokio::spawn(follow_stream(
            make_task(want.clone(), machine_key, TaskOpts::default(), link.clone(), tx, live.clone()),
            stop.clone(),
        ));
        let (ch, _, _) = hub.recv_sub().await;

        hub.send_synced(ch, false);
        assert_eq!(
            recv_update(&mut rx).await,
            ObservedUpdate::Missing {
                signer: machine_key,
                stream: want.stream,
            }
        );
        let gw_missing = recv_gateway(&mut gw_rx).await;
        assert_eq!((gw_missing["t"].as_str(), gw_missing["s"].as_u64()), (Some("missing"), Some(1)));
        assert_eq!(live.held(), 0);

        // Now stream appears and syncs.
        let mut writer = TestWriter::new(signer.clone(), want.stream);
        let rec0 = writer.append_index("s0", 8000);
        let h1 = writer.head(8000);
        hub.send_frame(Frame::Recs {
            ch,
            stream: want.stream,
            records: vec![rec0],
        });
        hub.send_frame(Frame::Head { ch, head: h1.encode() });
        // Already synced (from Missing), so the batch publishes and emits; a subsequent Synced re-emits and re-publishes cleanly.
        let u_batch = recv_update(&mut rx).await;
        assert_eq!(
            u_batch,
            ObservedUpdate::State {
                signer: machine_key,
                stream: want.stream,
                head_seq: Some(1),
                head_time_ms: Some(8000),
                head_key: Some(machine_key),
                at_ms: Some(8000),
                state: json!({"rows": {"claude/s0": {"source": "claude", "id": "s0"}}, "asOf": 8000}),
                index_rows: Some(vec!["claude/s0".into()]),
            }
        );
        let gw_pub = recv_gateway(&mut gw_rx).await;
        assert_eq!(gw_pub["t"], "copy");
        assert_eq!(gw_pub["reset"], true);
        assert_eq!(gw_pub["headSeq"], 1);
        assert_eq!(gw_pub["headTimeMs"], 8000);
        assert_eq!(live.held(), 1);
        assert_eq!(live.dir().borrow()[0].copy_as_of_ms, Some(8000));

        stop.cancel();
        task.await.unwrap();
        assert_eq!(drain_updates(&mut rx), vec![]);
        assert_eq!(hub.collect_unsubs().await, vec![ch]);
        hub.assert_channel_released(&link, ch).await;
    }

    // Part B: Synced clears dirty so no delayed timer emit fires afterwards, and updates slot stand before publish.
    {
        let want = want_for(Kind::Session, "s-sync-dirty");
        let live = make_live(machine_key);
        let (out, mut gw_rx) = Outbox::new(16, 1 << 20);
        let _gw = live
            .subscribe(Key::new(HOST, Kind::Session, "s-sync-dirty"), 1, &out, None, true)
            .unwrap();
        let (link, mut hub) = FakeHub::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let stop = CancellationToken::new();

        let task = tokio::spawn(follow_stream(
            make_task(want.clone(), machine_key, TaskOpts::default(), link.clone(), tx, live.clone()),
            stop.clone(),
        ));
        let (ch, _, _) = hub.recv_sub().await;
        let mut writer = TestWriter::new(signer.clone(), want.stream);
        let rec0 = writer.append_feed(0, json!([{"text": "init"}]));
        let h1 = writer.head(1_000);
        hub.send_frame(Frame::Recs {
            ch,
            stream: want.stream,
            records: vec![rec0],
        });
        hub.send_frame(Frame::Head { ch, head: h1.encode() });
        hub.send_synced(ch, true);

        let u1 = recv_update(&mut rx).await;
        assert_eq!(
            u1,
            ObservedUpdate::State {
                signer: machine_key,
                stream: want.stream,
                head_seq: Some(1),
                head_time_ms: Some(1_000),
                head_key: Some(machine_key),
                at_ms: Some(1_000),
                state: json!({
                    "started": true,
                    "start": 0,
                    "end": 1,
                    "items": [{"text": "init"}],
                    "base": null,
                    "before": null,
                    "fp": null,
                    "prefixFp": null
                }),
                index_rows: None,
            }
        );
        let gw1 = recv_gateway(&mut gw_rx).await;
        assert_eq!(
            (gw1["reset"].as_bool(), gw1["headSeq"].as_u64(), gw1["headTimeMs"].as_u64()),
            (Some(true), Some(1), Some(1_000))
        );

        // Within SESSION_WRITE_EVERY: batch marks dirty without emitting State.
        tokio::time::advance(Duration::from_secs(1)).await;
        let rec1 = writer.append_feed(1, json!([{"text": "queued"}]));
        let h2 = writer.head(2_000);
        hub.send_frame(Frame::Recs {
            ch,
            stream: want.stream,
            records: vec![rec1],
        });
        hub.send_frame(Frame::Head { ch, head: h2.encode() });
        let gw2 = recv_gateway(&mut gw_rx).await;
        assert_eq!(gw2["headSeq"], 2);
        assert_eq!(drain_updates(&mut rx), vec![]);

        // Second Synced clears dirty and emits immediately.
        hub.send_synced(ch, true);
        let u2 = recv_update(&mut rx).await;
        assert_eq!(
            u2,
            ObservedUpdate::State {
                signer: machine_key,
                stream: want.stream,
                head_seq: Some(2),
                head_time_ms: Some(2_000),
                head_key: Some(machine_key),
                at_ms: Some(2_000),
                state: json!({
                    "started": true,
                    "start": 0,
                    "end": 2,
                    "items": [{"text": "init"}, {"text": "queued"}],
                    "base": null,
                    "before": null,
                    "fp": null,
                    "prefixFp": null
                }),
                index_rows: None,
            }
        );
        let _gw_repub = recv_gateway(&mut gw_rx).await;

        // Advancing well past SESSION_WRITE_EVERY must NOT produce a duplicate delayed emit.
        tokio::time::advance(SESSION_WRITE_EVERY + Duration::from_secs(5)).await;
        tokio::task::yield_now().await;
        assert_eq!(drain_updates(&mut rx), vec![]);

        stop.cancel();
        task.await.unwrap();
        assert_eq!(hub.collect_unsubs().await, vec![ch]);
        hub.assert_channel_released(&link, ch).await;
    }

    // Part C: Synced when session state exceeds MAX_SESSION_BYTES marks TooLarge and breaks WITHOUT publishing.
    {
        let want = want_for(Kind::Session, "s-sync-huge");
        let cursor = StreamHead {
            stream: want.stream,
            next_seq: 1,
            epoch: 0,
            link: [3; 32],
            time_ms: 9_000,
        }
        .sign(&signer);
        let huge_item = "z".repeat(MAX_SESSION_BYTES);
        let huge_state = json!({
            "started": true,
            "start": 0,
            "end": 1,
            "items": [{"text": huge_item}],
            "base": null,
            "before": null,
            "fp": null,
            "prefixFp": null
        })
        .to_string();
        assert!(huge_state.len() > MAX_SESSION_BYTES);

        let live = make_live(machine_key);
        let (out, mut gw_rx) = Outbox::new(16, 32 * 1024 * 1024);
        let _gw = live.subscribe(Key::new(HOST, Kind::Session, "s-sync-huge"), 1, &out, None, true).unwrap();
        let (link, mut hub) = FakeHub::new();
        let (tx, mut rx) = mpsc::unbounded_channel();

        let task = tokio::spawn(follow_stream(
            make_task(
                want.clone(),
                machine_key,
                TaskOpts {
                    start: Start::Resume {
                        head: cursor,
                        state: huge_state,
                        head_key: machine_key,
                    },
                    ..TaskOpts::default()
                },
                link.clone(),
                tx,
                live.clone(),
            ),
            CancellationToken::new(),
        ));
        let (ch, _, _) = hub.recv_sub().await;
        hub.send_synced(ch, true);
        task.await.unwrap();

        assert_eq!(
            drain_updates(&mut rx),
            vec![ObservedUpdate::TooLarge {
                signer: machine_key,
                stream: want.stream,
            }]
        );
        // Gateway receives ONLY copy_error(too_large) — never a snapshot before it.
        let gw_frames = drain_gateway(&mut gw_rx);
        assert_eq!(gw_frames.len(), 1);
        assert_eq!(
            (gw_frames[0]["t"].as_str(), gw_frames[0]["code"].as_str()),
            (Some("copy_error"), Some("too_large"))
        );
        assert_eq!(out.take_ended(), vec![1]);
        assert_eq!(live.held(), 0);
        assert_eq!(hub.collect_unsubs().await, vec![ch]);
        hub.assert_channel_released(&link, ch).await;
    }
}

#[tokio::test(start_paused = true)]
async fn heartbeat_pre_sync_unpublished_published_interval_and_dirty_suppression() {
    let signer = signing_key(9);
    let machine_key = signer.verifying_key().to_bytes();

    // Part A: pre-sync empty heartbeat does nothing (no slot publish/deliver, no Update::Fresh).
    {
        let want = want_for(Kind::Status, "");
        let live = make_live(machine_key);
        let (out, mut gw_rx) = Outbox::new(16, 1 << 20);
        let _gw = live.subscribe(Key::new(HOST, Kind::Status, ""), 1, &out, None, true).unwrap();
        let (link, mut hub) = FakeHub::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let stop = CancellationToken::new();

        let task = tokio::spawn(follow_stream(
            make_task(want.clone(), machine_key, TaskOpts::default(), link.clone(), tx, live.clone()),
            stop.clone(),
        ));
        let (ch, _, _) = hub.recv_sub().await;
        let mut writer = TestWriter::new(signer.clone(), want.stream);
        let rec0 = writer.append_status(1, "pre");
        let h1 = writer.head(1_000);
        let h_beat = writer.head(2_000);
        hub.send_frame(Frame::Recs {
            ch,
            stream: want.stream,
            records: vec![rec0],
        });
        hub.send_frame(Frame::Head { ch, head: h1.encode() });
        // Second head at same seq while still unsynced -> Step::Released { reset: false, bodies: [] }.
        hub.send_frame(Frame::Head { ch, head: h_beat.encode() });
        // Let the task process both frames.
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        assert_eq!(drain_updates(&mut rx), vec![]);
        assert_eq!(drain_gateway(&mut gw_rx), Vec::<Value>::new());
        assert_eq!(live.held(), 0);

        stop.cancel();
        task.await.unwrap();
        assert_eq!(hub.collect_unsubs().await, vec![ch]);
        hub.assert_channel_released(&link, ch).await;
    }

    // Part B & C: synced & unpublished heartbeat publishes (dropping lock first) and emits Fresh;
    // subsequent published heartbeats deliver to gateway every time and emit Fresh only after FRESH_EVERY.
    {
        let want = want_for(Kind::Status, "");
        let mut writer = TestWriter::new(signer.clone(), want.stream);
        let _ = writer.append_status(1, "box");
        let cursor = writer.head(10_000);

        let live = make_live(machine_key);
        let (out, mut gw_rx) = Outbox::new(16, 1 << 20);
        let _gw = live.subscribe(Key::new(HOST, Kind::Status, ""), 1, &out, None, true).unwrap();
        let (link, mut hub) = FakeHub::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let stop = CancellationToken::new();

        let task = tokio::spawn(follow_stream(
            make_task(
                want.clone(),
                machine_key,
                TaskOpts {
                    start: Start::Resume {
                        head: cursor,
                        state: r#"{"asOf":1,"displayName":"box"}"#.into(),
                        head_key: machine_key,
                    },
                    ..TaskOpts::default()
                },
                link.clone(),
                tx,
                live.clone(),
            ),
            stop.clone(),
        ));
        let (ch, _, from_seq) = hub.recv_sub().await;
        assert_eq!(from_seq, 1);

        // Missing sets synced=true while leaving published=false.
        hub.send_synced(ch, false);
        assert_eq!(
            recv_update(&mut rx).await,
            ObservedUpdate::Missing {
                signer: machine_key,
                stream: want.stream,
            }
        );
        let gw_missing = recv_gateway(&mut gw_rx).await;
        assert_eq!((gw_missing["t"].as_str(), gw_missing["s"].as_u64()), (Some("missing"), Some(1)));
        assert_eq!(live.held(), 0);

        // Heartbeat 1 (synced && !published): drops slot lock before live.publish, publishes snapshot, emits Fresh.
        let beat1 = writer.head(20_000);
        hub.send_frame(Frame::Head { ch, head: beat1.encode() });
        assert_eq!(
            recv_update(&mut rx).await,
            ObservedUpdate::Fresh {
                signer: machine_key,
                stream: want.stream,
                head_seq: 1,
                head_time_ms: 20_000,
                at_ms: Some(20_000),
            }
        );
        let gw_pub = recv_gateway(&mut gw_rx).await;
        assert_eq!(
            (
                gw_pub["t"].as_str(),
                gw_pub["reset"].as_bool(),
                gw_pub["headSeq"].as_u64(),
                gw_pub["headTimeMs"].as_u64()
            ),
            (Some("copy"), Some(true), Some(1), Some(20_000))
        );
        assert_eq!(live.held(), 1);

        // Heartbeat 2 within FRESH_EVERY: delivers to gateway at once, suppresses Fresh.
        tokio::time::advance(FRESH_EVERY - Duration::from_secs(1)).await;
        let beat2 = writer.head(30_000);
        hub.send_frame(Frame::Head { ch, head: beat2.encode() });
        let gw_beat2 = recv_gateway(&mut gw_rx).await;
        assert_eq!(
            (
                gw_beat2["t"].as_str(),
                gw_beat2["reset"].is_null(),
                gw_beat2["bodies"].clone(),
                gw_beat2["headTimeMs"].as_u64()
            ),
            (Some("copy"), true, json!([]), Some(30_000))
        );
        assert_eq!(drain_updates(&mut rx), vec![]);

        // Heartbeat 3 once FRESH_EVERY has elapsed: delivers to gateway AND emits Fresh.
        tokio::time::advance(Duration::from_secs(1)).await;
        let beat3 = writer.head(40_000);
        hub.send_frame(Frame::Head { ch, head: beat3.encode() });
        assert_eq!(
            recv_update(&mut rx).await,
            ObservedUpdate::Fresh {
                signer: machine_key,
                stream: want.stream,
                head_seq: 1,
                head_time_ms: 40_000,
                at_ms: Some(40_000),
            }
        );
        let gw_beat3 = recv_gateway(&mut gw_rx).await;
        assert_eq!((gw_beat3["bodies"].clone(), gw_beat3["headTimeMs"].as_u64()), (json!([]), Some(40_000)));

        stop.cancel();
        task.await.unwrap();
        assert_eq!(drain_updates(&mut rx), vec![]);
        assert_eq!(hub.collect_unsubs().await, vec![ch]);
        hub.assert_channel_released(&link, ch).await;
    }

    // Part D: dirty == true suppresses Update::Fresh even when last_fresh is None, while still delivering to gateway.
    {
        let want = want_for(Kind::Session, "s-dirty-hb");
        let live = make_live(machine_key);
        let (out, mut gw_rx) = Outbox::new(16, 1 << 20);
        let _gw = live.subscribe(Key::new(HOST, Kind::Session, "s-dirty-hb"), 1, &out, None, true).unwrap();
        let (link, mut hub) = FakeHub::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let stop = CancellationToken::new();

        let task = tokio::spawn(follow_stream(
            make_task(want.clone(), machine_key, TaskOpts::default(), link.clone(), tx, live.clone()),
            stop.clone(),
        ));
        let (ch, _, _) = hub.recv_sub().await;
        let mut writer = TestWriter::new(signer.clone(), want.stream);
        let rec0 = writer.append_feed(0, json!([{"text": "a"}]));
        hub.send_frame(Frame::Recs {
            ch,
            stream: want.stream,
            records: vec![rec0],
        });
        hub.send_frame(Frame::Head {
            ch,
            head: writer.head(1_000).encode(),
        });
        hub.send_synced(ch, true);
        let _u_sync = recv_update(&mut rx).await;
        let _gw_sync = recv_gateway(&mut gw_rx).await;

        // Batch within SESSION_WRITE_EVERY sets dirty=true.
        tokio::time::advance(Duration::from_secs(1)).await;
        let rec1 = writer.append_feed(1, json!([{"text": "b"}]));
        hub.send_frame(Frame::Recs {
            ch,
            stream: want.stream,
            records: vec![rec1],
        });
        hub.send_frame(Frame::Head {
            ch,
            head: writer.head(2_000).encode(),
        });
        let gw_b = recv_gateway(&mut gw_rx).await;
        assert_eq!(gw_b["headSeq"], 2);
        assert_eq!(drain_updates(&mut rx), vec![]);

        // Heartbeat while dirty=true (last_fresh is still None): gateway gets heartbeat, NO Update::Fresh!
        let beat = writer.head(3_000);
        hub.send_frame(Frame::Head { ch, head: beat.encode() });
        let gw_hb = recv_gateway(&mut gw_rx).await;
        assert_eq!(
            (gw_hb["bodies"].clone(), gw_hb["headSeq"].as_u64(), gw_hb["headTimeMs"].as_u64()),
            (json!([]), Some(2), Some(3_000))
        );
        assert_eq!(drain_updates(&mut rx), vec![]);

        stop.cancel();
        task.await.unwrap();
        assert_eq!(drain_updates(&mut rx), vec![]);
        assert_eq!(hub.collect_unsubs().await, vec![ch]);
        hub.assert_channel_released(&link, ch).await;
    }
}

#[tokio::test(start_paused = true)]
async fn released_batch_reset_pre_sync_and_kind_throttling() {
    let signer = signing_key(12);
    let machine_key = signer.verifying_key().to_bytes();

    // Part A: pre-sync batch does not emit or publish; Synced publishes & emits;
    // Gone + new records resets fold and delivers reset snapshot; Session throttles until SESSION_WRITE_EVERY.
    {
        let want = want_for(Kind::Session, "s-batch");
        let live = make_live(machine_key);
        let (out, mut gw_rx) = Outbox::new(16, 1 << 20);
        let _gw = live.subscribe(Key::new(HOST, Kind::Session, "s-batch"), 1, &out, None, true).unwrap();
        let (link, mut hub) = FakeHub::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let stop = CancellationToken::new();

        let task = tokio::spawn(follow_stream(
            make_task(want.clone(), machine_key, TaskOpts::default(), link.clone(), tx, live.clone()),
            stop.clone(),
        ));
        let (ch, _, _) = hub.recv_sub().await;
        let mut writer = TestWriter::new(signer.clone(), want.stream);
        let rec0 = writer.append_feed(0, json!([{"text": "old"}]));
        hub.send_frame(Frame::Recs {
            ch,
            stream: want.stream,
            records: vec![rec0],
        });
        hub.send_frame(Frame::Head {
            ch,
            head: writer.head(1_000).encode(),
        });
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        // Pre-sync: folded locally only; no State emitted, nothing published to gateway.
        assert_eq!(drain_updates(&mut rx), vec![]);
        assert_eq!(drain_gateway(&mut gw_rx), Vec::<Value>::new());
        assert_eq!(live.held(), 0);

        hub.send_synced(ch, true);
        let u_sync = recv_update(&mut rx).await;
        assert_eq!(
            u_sync,
            ObservedUpdate::State {
                signer: machine_key,
                stream: want.stream,
                head_seq: Some(1),
                head_time_ms: Some(1_000),
                head_key: Some(machine_key),
                at_ms: Some(1_000),
                state: json!({
                    "started": true,
                    "start": 0,
                    "end": 1,
                    "items": [{"text": "old"}],
                    "base": null,
                    "before": null,
                    "fp": null,
                    "prefixFp": null
                }),
                index_rows: None,
            }
        );
        let gw_sync = recv_gateway(&mut gw_rx).await;
        assert_eq!(gw_sync["bodies"][0]["items"], json!([{"text": "old"}]));

        // Within SESSION_WRITE_EVERY: two session batches deliver to gateway at once, held back from Update::State.
        tokio::time::advance(Duration::from_secs(2)).await;
        let rec1 = writer.append_feed(1, json!([{"text": "m1"}]));
        hub.send_frame(Frame::Recs {
            ch,
            stream: want.stream,
            records: vec![rec1],
        });
        hub.send_frame(Frame::Head {
            ch,
            head: writer.head(2_000).encode(),
        });
        let gw1 = recv_gateway(&mut gw_rx).await;
        assert_eq!(
            (gw1["reset"].is_null(), gw1["headSeq"].as_u64(), gw1["bodies"][0]["items"].clone()),
            (true, Some(2), json!([{"text": "m1"}]))
        );
        assert_eq!(drain_updates(&mut rx), vec![]);

        tokio::time::advance(Duration::from_secs(3)).await;
        let rec2 = writer.append_feed(2, json!([{"text": "m2"}]));
        hub.send_frame(Frame::Recs {
            ch,
            stream: want.stream,
            records: vec![rec2],
        });
        hub.send_frame(Frame::Head {
            ch,
            head: writer.head(3_000).encode(),
        });
        let gw2 = recv_gateway(&mut gw_rx).await;
        assert_eq!(gw2["headSeq"], 3);
        assert_eq!(drain_updates(&mut rx), vec![]);

        // Reaching SESSION_WRITE_EVERY fires the sleep_until arm and emits one combined State.
        tokio::time::advance(SESSION_WRITE_EVERY - Duration::from_secs(5)).await;
        let u_timer = recv_update(&mut rx).await;
        assert_eq!(
            u_timer,
            ObservedUpdate::State {
                signer: machine_key,
                stream: want.stream,
                head_seq: Some(3),
                head_time_ms: Some(3_000),
                head_key: Some(machine_key),
                at_ms: Some(3_000),
                state: json!({
                    "started": true,
                    "start": 0,
                    "end": 3,
                    "items": [{"text": "old"}, {"text": "m1"}, {"text": "m2"}],
                    "base": null,
                    "before": null,
                    "fp": null,
                    "prefixFp": null
                }),
                index_rows: None,
            }
        );

        // Advance past SESSION_WRITE_EVERY, then Gone + rewritten stream triggers reset=true.
        tokio::time::advance(SESSION_WRITE_EVERY).await;
        hub.send_frame(Frame::Gone {
            ch,
            stream: want.stream,
            first_seq: 10,
        });
        let mut rebuilt = TestWriter::new(signer.clone(), want.stream);
        let r0 = rebuilt.append_feed(0, json!([{"text": "rebuilt"}]));
        hub.send_frame(Frame::Recs {
            ch,
            stream: want.stream,
            records: vec![r0],
        });
        hub.send_frame(Frame::Head {
            ch,
            head: rebuilt.head(4_000).encode(),
        });
        let u_reset = recv_update(&mut rx).await;
        assert_eq!(
            u_reset,
            ObservedUpdate::State {
                signer: machine_key,
                stream: want.stream,
                head_seq: Some(1),
                head_time_ms: Some(4_000),
                head_key: Some(machine_key),
                at_ms: Some(4_000),
                state: json!({
                    "started": true,
                    "start": 0,
                    "end": 1,
                    "items": [{"text": "rebuilt"}],
                    "base": null,
                    "before": null,
                    "fp": null,
                    "prefixFp": null
                }),
                index_rows: None,
            }
        );
        let gw_reset = recv_gateway(&mut gw_rx).await;
        assert_eq!(
            (
                gw_reset["reset"].as_bool(),
                gw_reset["headSeq"].as_u64(),
                gw_reset["bodies"][0]["items"].clone()
            ),
            (Some(true), Some(1), json!([{"text": "rebuilt"}]))
        );

        // Empty reset (Gone + empty head at seq 0 with newer time_ms) is NOT a heartbeat: resets fold to empty!
        tokio::time::advance(SESSION_WRITE_EVERY).await;
        hub.send_frame(Frame::Gone {
            ch,
            stream: want.stream,
            first_seq: 10,
        });
        let empty_writer = TestWriter::new(signer.clone(), want.stream);
        hub.send_frame(Frame::Head {
            ch,
            head: empty_writer.head(5_000).encode(),
        });
        let u_empty_reset = recv_update(&mut rx).await;
        assert_eq!(
            u_empty_reset,
            ObservedUpdate::State {
                signer: machine_key,
                stream: want.stream,
                head_seq: Some(0),
                head_time_ms: Some(5_000),
                head_key: Some(machine_key),
                at_ms: Some(5_000),
                state: json!({
                    "started": false,
                    "start": 0,
                    "end": 0,
                    "items": [],
                    "base": null,
                    "before": null,
                    "fp": null,
                    "prefixFp": null
                }),
                index_rows: None,
            }
        );
        let gw_empty_reset = recv_gateway(&mut gw_rx).await;
        assert_eq!(
            (gw_empty_reset["reset"].as_bool(), gw_empty_reset["bodies"].clone()),
            (Some(true), json!([]))
        );

        stop.cancel();
        task.await.unwrap();
        assert_eq!(drain_updates(&mut rx), vec![]);
        assert_eq!(hub.collect_unsubs().await, vec![ch]);
        hub.assert_channel_released(&link, ch).await;
    }

    // Part B: non-Session streams (Kind::Status) emit every post-sync batch immediately without throttling.
    {
        let want = want_for(Kind::Status, "");
        let live = make_live(machine_key);
        let (out, mut gw_rx) = Outbox::new(16, 1 << 20);
        let _gw = live.subscribe(Key::new(HOST, Kind::Status, ""), 1, &out, None, true).unwrap();
        let (link, mut hub) = FakeHub::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let stop = CancellationToken::new();

        let task = tokio::spawn(follow_stream(
            make_task(want.clone(), machine_key, TaskOpts::default(), link.clone(), tx, live.clone()),
            stop.clone(),
        ));
        let (ch, _, _) = hub.recv_sub().await;
        hub.send_synced(ch, true);
        let _u_sync = recv_update(&mut rx).await;
        let _gw_sync = recv_gateway(&mut gw_rx).await;

        let mut writer = TestWriter::new(signer.clone(), want.stream);
        for (i, label) in [(1u64, "first"), (2u64, "second")] {
            let rec = writer.append_status(i, label);
            hub.send_frame(Frame::Recs {
                ch,
                stream: want.stream,
                records: vec![rec],
            });
            hub.send_frame(Frame::Head {
                ch,
                head: writer.head(i * 1000).encode(),
            });
            // No clock advance: Status emits immediately every time.
            assert_eq!(
                recv_update(&mut rx).await,
                ObservedUpdate::State {
                    signer: machine_key,
                    stream: want.stream,
                    head_seq: Some(i),
                    head_time_ms: Some(i * 1000),
                    head_key: Some(machine_key),
                    at_ms: Some(i * 1000),
                    state: json!({"asOf": i, "displayName": label}),
                    index_rows: None,
                }
            );
            let gw = recv_gateway(&mut gw_rx).await;
            assert_eq!(gw["headSeq"], i);
        }

        stop.cancel();
        task.await.unwrap();
        assert_eq!(drain_updates(&mut rx), vec![]);
        assert_eq!(hub.collect_unsubs().await, vec![ch]);
        hub.assert_channel_released(&link, ch).await;
    }
}

#[tokio::test]
async fn batch_fold_bad_retracts_under_slot_lock_when_published_and_skips_retract_when_unpublished() {
    let signer = signing_key(13);
    let machine_key = signer.verifying_key().to_bytes();

    // Part A: published stream receives a batch where body 0 applies and body 1 fails -> retracts before failing.
    {
        let want = want_for(Kind::Session, "s-retract");
        let live = make_live(machine_key);
        let (out, mut gw_rx) = Outbox::new(16, 1 << 20);
        let _gw = live.subscribe(Key::new(HOST, Kind::Session, "s-retract"), 1, &out, None, true).unwrap();
        let (link, mut hub) = FakeHub::new();
        let (tx, mut rx) = mpsc::unbounded_channel();

        let task = tokio::spawn(follow_stream(
            make_task(want.clone(), machine_key, TaskOpts::default(), link.clone(), tx, live.clone()),
            CancellationToken::new(),
        ));
        let (ch, _, _) = hub.recv_sub().await;
        let mut writer = TestWriter::new(signer.clone(), want.stream);
        let rec0 = writer.append_feed(0, json!([{"text": "good0"}]));
        hub.send_frame(Frame::Recs {
            ch,
            stream: want.stream,
            records: vec![rec0],
        });
        hub.send_frame(Frame::Head {
            ch,
            head: writer.head(1_000).encode(),
        });
        hub.send_synced(ch, true);
        let _u_sync = recv_update(&mut rx).await;
        let _gw_sync = recv_gateway(&mut gw_rx).await;
        assert_eq!(live.held(), 1);

        // One head covering two bodies: first succeeds (mutating slot), second jumps past endIndex -> FoldError::Bad.
        let rec1 = writer.append_feed(1, json!([{"text": "half-applied"}]));
        let rec2 = writer.append_feed(99, json!([]));
        hub.send_frame(Frame::Recs {
            ch,
            stream: want.stream,
            records: vec![rec1, rec2],
        });
        hub.send_frame(Frame::Head {
            ch,
            head: writer.head(2_000).encode(),
        });

        let u_fail = recv_update(&mut rx).await;
        // Retract must already have happened by the time Update::Failed is observed.
        assert_eq!(live.held(), 0, "published slot must be retracted on FoldError::Bad");
        match u_fail {
            ObservedUpdate::Failed {
                signer: got_signer,
                stream,
                error,
                unauthorized,
            } => {
                assert_eq!((got_signer, stream, unauthorized), (machine_key, want.stream, false));
                assert!(!error.is_empty());
            }
            other => panic!("expected Failed, got {other:?}"),
        }
        task.await.unwrap();
        assert_eq!(drain_updates(&mut rx), vec![]);
        assert_eq!(drain_gateway(&mut gw_rx), Vec::<Value>::new());

        // A new subscriber must NOT receive the half-applied fold.
        let (out2, mut gw_rx2) = Outbox::new(16, 1 << 20);
        let _gw2 = live.subscribe(Key::new(HOST, Kind::Session, "s-retract"), 2, &out2, None, true).unwrap();
        assert_eq!(drain_gateway(&mut gw_rx2), Vec::<Value>::new());
        assert_eq!(hub.collect_unsubs().await, vec![ch]);
        hub.assert_channel_released(&link, ch).await;
    }

    // Part B: unpublished stream (pre-sync) failing with FoldError::Bad does NOT retract an existing preloaded slot.
    {
        let want = want_for(Kind::Session, "s-no-retract");
        let live = make_live(machine_key);
        let preloaded = Arc::new(Mutex::new(Published::new(Fold::empty(Kind::Session), 0, 0)));
        assert!(live.preload(&Key::new(HOST, Kind::Session, "s-no-retract"), 0, &preloaded));
        assert_eq!(live.held(), 1);

        let (link, mut hub) = FakeHub::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(follow_stream(
            make_task(want.clone(), machine_key, TaskOpts::default(), link.clone(), tx, live.clone()),
            CancellationToken::new(),
        ));
        let (ch, _, _) = hub.recv_sub().await;
        let mut writer = TestWriter::new(signer.clone(), want.stream);
        // Wrong format body on a Session stream -> FoldError::Bad while unpublished.
        let bad = writer.append_status(1, "wrong-kind");
        hub.send_frame(Frame::Recs {
            ch,
            stream: want.stream,
            records: vec![bad],
        });
        hub.send_frame(Frame::Head {
            ch,
            head: writer.head(1_000).encode(),
        });

        task.await.unwrap();
        let updates = drain_updates(&mut rx);
        assert_eq!(updates.len(), 1);
        assert!(matches!(updates[0], ObservedUpdate::Failed { unauthorized: false, .. }));
        assert_eq!(live.held(), 1, "preloaded slot must remain published");
        assert_eq!(hub.collect_unsubs().await, vec![ch]);
        hub.assert_channel_released(&link, ch).await;
    }
}

#[tokio::test(start_paused = true)]
async fn batch_fold_too_large_and_emit_too_large_on_batch_and_timer() {
    let signer = signing_key(14);
    let machine_key = signer.verifying_key().to_bytes();

    // Part A: FoldError::TooLarge during handle_batch marks gateway too_large and emits Update::TooLarge.
    {
        let want = want_for(Kind::Session, "s-fold-huge");
        let mut writer = TestWriter::new(signer.clone(), want.stream);
        let _ = writer.append_feed(0, json!([{"text": "seed"}]));
        let cursor = writer.head(1_000);
        // Resume with a state whose single item is just under MAX_SESSION_BYTES so one small append triggers FoldError::TooLarge.
        let near_cap = "a".repeat(MAX_SESSION_BYTES - 200);
        let near_state = json!({
            "started": true,
            "start": 0,
            "end": 1,
            "items": [{"text": near_cap}],
            "base": null,
            "before": null,
            "fp": null,
            "prefixFp": null
        })
        .to_string();
        assert!(near_state.len() <= MAX_SESSION_BYTES);

        let live = make_live(machine_key);
        let (out, mut gw_rx) = Outbox::new(16, 32 * 1024 * 1024);
        let _gw = live.subscribe(Key::new(HOST, Kind::Session, "s-fold-huge"), 1, &out, None, true).unwrap();
        let (link, mut hub) = FakeHub::new();
        let (tx, mut rx) = mpsc::unbounded_channel();

        let task = tokio::spawn(follow_stream(
            make_task(
                want.clone(),
                machine_key,
                TaskOpts {
                    start: Start::Resume {
                        head: cursor,
                        state: near_state,
                        head_key: machine_key,
                    },
                    ..TaskOpts::default()
                },
                link.clone(),
                tx,
                live.clone(),
            ),
            CancellationToken::new(),
        ));
        let (ch, _, _) = hub.recv_sub().await;
        hub.send_synced(ch, true);
        assert!(matches!(recv_update(&mut rx).await, ObservedUpdate::State { .. }));
        let _gw_sync = recv_gateway(&mut gw_rx).await;

        let overflow = "b".repeat(500);
        let rec1 = writer.append_feed(1, json!([{"text": overflow}]));
        hub.send_frame(Frame::Recs {
            ch,
            stream: want.stream,
            records: vec![rec1],
        });
        hub.send_frame(Frame::Head {
            ch,
            head: writer.head(2_000).encode(),
        });

        task.await.unwrap();
        assert_eq!(
            drain_updates(&mut rx),
            vec![ObservedUpdate::TooLarge {
                signer: machine_key,
                stream: want.stream,
            }]
        );
        let gw_end = recv_gateway(&mut gw_rx).await;
        assert_eq!((gw_end["t"].as_str(), gw_end["code"].as_str()), (Some("copy_error"), Some("too_large")));
        assert_eq!(out.take_ended(), vec![1]);
        assert_eq!(live.held(), 0);
        assert_eq!(hub.collect_unsubs().await, vec![ch]);
        hub.assert_channel_released(&link, ch).await;
    }

    // Part B & C: Fold::apply succeeds (item sizes sum <= MAX_SESSION_BYTES) while Fold::to_json exceeds MAX_SESSION_BYTES,
    // exercising emit().is_err() on both an immediate post-sync batch and the sleep_until timer flush.
    for via_timer in [false, true] {
        let name = if via_timer { "s-emit-timer" } else { "s-emit-now" };
        let want = want_for(Kind::Session, name);
        let mut writer = TestWriter::new(signer.clone(), want.stream);
        let _ = writer.append_feed(0, json!([{"text": "seed"}]));
        let cursor = writer.head(1_000);

        // First item takes (MAX_SESSION_BYTES - 500) bytes of item_size; JSON wrapper adds ~92 bytes,
        // so initial state is well under MAX_SESSION_BYTES and Synced succeeds.
        let first_payload = "a".repeat(MAX_SESSION_BYTES - 500);
        let initial_state = json!({
            "started": true,
            "start": 0,
            "end": 1,
            "items": [{"text": first_payload}],
            "base": null,
            "before": null,
            "fp": null,
            "prefixFp": null
        })
        .to_string();
        assert!(initial_state.len() < MAX_SESSION_BYTES);

        let live = make_live(machine_key);
        let (out, mut gw_rx) = Outbox::new(16, 32 * 1024 * 1024);
        let _gw = live.subscribe(Key::new(HOST, Kind::Session, name), 1, &out, None, true).unwrap();
        let (link, mut hub) = FakeHub::new();
        let (tx, mut rx) = mpsc::unbounded_channel();

        let task = tokio::spawn(follow_stream(
            make_task(
                want.clone(),
                machine_key,
                TaskOpts {
                    start: Start::Resume {
                        head: cursor,
                        state: initial_state,
                        head_key: machine_key,
                    },
                    ..TaskOpts::default()
                },
                link.clone(),
                tx,
                live.clone(),
            ),
            CancellationToken::new(),
        ));
        let (ch, _, _) = hub.recv_sub().await;
        hub.send_synced(ch, true);
        assert!(matches!(recv_update(&mut rx).await, ObservedUpdate::State { .. }));
        let _gw_sync = recv_gateway(&mut gw_rx).await;

        if !via_timer {
            // Advance past SESSION_WRITE_EVERY so the next batch calls emit() immediately.
            tokio::time::advance(SESSION_WRITE_EVERY).await;
        } else {
            // Stay within SESSION_WRITE_EVERY so the next batch sets dirty=true and waits for sleep_until.
            tokio::time::advance(Duration::from_secs(1)).await;
        }

        // Second item makes sum(item_size) == MAX_SESSION_BYTES - 45 (passes Fold::apply)
        // while FeedCopy's JSON wrapper (~92 bytes) pushes state.len() > MAX_SESSION_BYTES (fails emit).
        let second_payload = "b".repeat(440);
        let rec1 = writer.append_feed(1, json!([{"text": second_payload}]));
        hub.send_frame(Frame::Recs {
            ch,
            stream: want.stream,
            records: vec![rec1],
        });
        hub.send_frame(Frame::Head {
            ch,
            head: writer.head(2_000).encode(),
        });

        if via_timer {
            // Gateway got the live delivery; no TooLarge until the throttle timer fires.
            let gw_live = recv_gateway(&mut gw_rx).await;
            assert_eq!(gw_live["t"], "copy");
            assert_eq!(drain_updates(&mut rx), vec![]);
            tokio::time::advance(SESSION_WRITE_EVERY).await;
        } else {
            let gw_live = recv_gateway(&mut gw_rx).await;
            assert_eq!(gw_live["t"], "copy");
        }

        task.await.unwrap();
        assert_eq!(
            drain_updates(&mut rx),
            vec![ObservedUpdate::TooLarge {
                signer: machine_key,
                stream: want.stream,
            }]
        );
        let gw_end = recv_gateway(&mut gw_rx).await;
        assert_eq!((gw_end["t"].as_str(), gw_end["code"].as_str()), (Some("copy_error"), Some("too_large")));
        assert_eq!(out.take_ended(), vec![1]);
        assert_eq!(live.held(), 0);
        assert_eq!(hub.collect_unsubs().await, vec![ch]);
        hub.assert_channel_released(&link, ch).await;
    }
}

#[tokio::test(start_paused = true)]
async fn epilogue_flushes_dirty_on_link_close_but_not_on_stop_cancel() {
    let signer = signing_key(15);
    let machine_key = signer.verifying_key().to_bytes();

    for cancel_with_stop in [false, true] {
        let name = if cancel_with_stop { "s-stop" } else { "s-close" };
        let want = want_for(Kind::Session, name);
        let live = make_live(machine_key);
        let (out, mut gw_rx) = Outbox::new(16, 1 << 20);
        let _gw = live.subscribe(Key::new(HOST, Kind::Session, name), 1, &out, None, true).unwrap();
        let (link, mut hub) = FakeHub::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let stop = CancellationToken::new();

        let task = tokio::spawn(follow_stream(
            make_task(want.clone(), machine_key, TaskOpts::default(), link.clone(), tx, live.clone()),
            stop.clone(),
        ));
        let (ch, _, _) = hub.recv_sub().await;
        let mut writer = TestWriter::new(signer.clone(), want.stream);
        let rec0 = writer.append_feed(0, json!([{"text": "zero"}]));
        hub.send_frame(Frame::Recs {
            ch,
            stream: want.stream,
            records: vec![rec0],
        });
        hub.send_frame(Frame::Head {
            ch,
            head: writer.head(1_000).encode(),
        });
        hub.send_synced(ch, true);

        let u_sync = recv_update(&mut rx).await;
        assert_eq!(
            u_sync,
            ObservedUpdate::State {
                signer: machine_key,
                stream: want.stream,
                head_seq: Some(1),
                head_time_ms: Some(1_000),
                head_key: Some(machine_key),
                at_ms: Some(1_000),
                state: json!({
                    "started": true,
                    "start": 0,
                    "end": 1,
                    "items": [{"text": "zero"}],
                    "base": null,
                    "before": null,
                    "fp": null,
                    "prefixFp": null
                }),
                index_rows: None,
            }
        );
        let _gw_sync = recv_gateway(&mut gw_rx).await;

        // Fold one more batch within SESSION_WRITE_EVERY -> dirty=true, not emitted yet.
        tokio::time::advance(Duration::from_secs(1)).await;
        let rec1 = writer.append_feed(1, json!([{"text": "unsent"}]));
        hub.send_frame(Frame::Recs {
            ch,
            stream: want.stream,
            records: vec![rec1],
        });
        hub.send_frame(Frame::Head {
            ch,
            head: writer.head(2_000).encode(),
        });
        let gw_live = recv_gateway(&mut gw_rx).await;
        assert_eq!(gw_live["headSeq"], 2);
        assert_eq!(drain_updates(&mut rx), vec![]);

        if cancel_with_stop {
            stop.cancel();
        } else {
            hub.close();
        }
        task.await.unwrap();

        let tail = drain_updates(&mut rx);
        if cancel_with_stop {
            assert_eq!(tail, vec![], "stop.cancel() must NOT flush dirty state");
            assert_eq!(hub.collect_unsubs().await, vec![ch]);
            hub.assert_channel_released(&link, ch).await;
        } else {
            assert_eq!(
                tail,
                vec![ObservedUpdate::State {
                    signer: machine_key,
                    stream: want.stream,
                    head_seq: Some(2),
                    head_time_ms: Some(2_000),
                    head_key: Some(machine_key),
                    at_ms: Some(2_000),
                    state: json!({
                        "started": true,
                        "start": 0,
                        "end": 2,
                        "items": [{"text": "zero"}, {"text": "unsent"}],
                        "base": null,
                        "before": null,
                        "fp": null,
                        "prefixFp": null
                    }),
                    index_rows: None,
                }],
                "link close with dirty=true must flush final state"
            );
            assert_eq!(hub.collect_unsubs().await, vec![ch]);
        }
    }
}
